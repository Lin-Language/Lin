# Architecture Decision Records

> **Numbering note.** ADRs run **ADR-001 … ADR-092**, assigned in rough chronological
> order; the numbering is **not** contiguous by topic and a few records appear out of
> sequence (ADR-076/077/079). A 2026 rationalisation removed the bodies of records whose
> decisions were later **reversed or abandoned** and folded same-topic records into the
> survivor that owns the topic (each survivor carries a "Supersedes/absorbs" note). To keep
> the many existing cross-references resolving — code comments, the spec, and other ADRs all
> cite these numbers — each removed record is retained as a **one-line tombstone** pointing
> to its survivor rather than deleted outright: ADR-020 → ADR-028, ADR-039 → ADR-028/029/030,
> ADR-047 → ADR-052, ADR-056 → ADR-055, ADR-062 → ADR-069, ADR-063 → ADR-069,
> ADR-073 → ADR-075.

## ADR-001: Static typing via lin-check

**Decision**: All Lin programs are type-checked before codegen. The `lin-check` crate performs bidirectional inference, structural typing, union narrowing, and exhaustiveness checking. Runtime type tags still exist in the runtime for `is`/`has` pattern dispatch, but no program should reach codegen with unresolved type errors.

**Rationale**: A full bidirectional type system with generics, variance, and numeric widening allows LLVM to emit unboxed primitives and enables helpful compile-time error messages.

**Consequence**: Type annotations are parsed, checked, and emitted into `TypedModule`. The `lin-check` crate owns all type inference logic.

## ADR-002: Minimal built-ins, stdlib for iteration

**Decision**: Only `lin_for` and `lin_iter` are compiler intrinsics with special codegen. Higher-level functions (`map`, `filter`, `reduce`, `range`, `iterOf`) are implemented in `.lin` stdlib files (`std/array`) and must be explicitly imported by user code.

**Rationale**: `lin_for` and `lin_iter` require special compiler treatment (inline loop emission, iterator struct construction). All other iteration functions can be expressed in Lin itself. Keeping intrinsics minimal means the runtime stays small and the stdlib is readable Lin code.

**Consequence**: `range()` returns a lazy `Iterator`. User code imports `map`, `filter`, `reduce`, etc. from `std/array`. The compiler recognises `lin_for`/`lin_iter` by name and emits them as native loops rather than function calls.

## ADR-003: Objects suppress indentation tracking

**Decision**: When inside `{ }` (brace depth > 0), the lexer suppresses newline tokens and indentation tracking (no INDENT/DEDENT emitted). The same suppression applies inside `( )` and `[ ]`.

**Rationale**: Multi-line JSON object literals must not trigger block parsing.

**Consequence**: You cannot have indentation-significant syntax inside object literals (which is fine — object values are expressions, not statements).

**Absorbs an earlier indentation-flag fix.** The `at_line_start` flag is reset to false unconditionally at the top of `next_token()`, not only when entering `handle_indentation()`. Otherwise a newline inside braces (e.g. a multi-line `import { ... } from "path"`) left the flag stale, and when the closing brace returned depth to 0 it triggered a spurious INDENT on the next token. Always clearing the flag eliminates that whole class of bug with no behavioural change elsewhere.

## ADR-004: String interpolation as compound token

**Decision**: The lexer produces a single `InterpString(Vec<InterpPart>)` token for interpolated strings. Each `InterpPart::Expr` contains its own sub-token-stream that the parser processes independently.

**Rationale**: The initial approach of inlining interpolation tokens into the main token stream caused ordering issues with the pending-token queue. A compound token with embedded sub-streams is self-contained and avoids interaction with indentation tracking.

**Consequence**: Interpolation expressions are parsed in isolation (no access to outer indentation context), which is fine since they're always single expressions.

## ADR-005: Dot-chaining across newlines via lookahead

**Decision**: The parser's postfix expression loop checks for `.` across newline boundaries using a save/restore pattern. If a newline is followed by `.`, parsing continues the dot chain. Otherwise, position is restored.

**Rationale**: The spec requires `x\n  .f()` to chain. But aggressively skipping all indentation tokens breaks block structure. The save/restore pattern is conservative — it only consumes whitespace tokens when followed by a dot.

**Consequence**: Dot-chaining works across lines without breaking function bodies or if-then-else blocks.

**Also covers `&&`/`||` continuation lines.** The same save/restore lookahead is used for `&&`/`||` continuation lines: `parse_and_expr`/`parse_or_expr` use a `skip_continuation_newline` helper that looks past a Newline token for the operator (the lexer suppresses INDENT/DEDENT for lines starting with `&&`/`||` per spec §2.2 but still emits a trailing Newline). Without it, `x >= 5\n  && active` would parse as just `x >= 5`; with it, multi-line boolean expressions and `if` conditions with continuation lines work as specified.

## ADR-006: Bare identifier lambdas

**Decision**: The parser recognizes `name => body` (without parentheses) as a single-parameter lambda when used as a function argument.

**Rationale**: The spec's examples use this form extensively (`x => x * 2`, `n => print(n)`). Without this, every callback would need `(x) => x * 2`.

**Consequence**: `is_bare_lambda()` check applies only in argument position. A standalone `name => ...` at statement level would be ambiguous (could be assignment with `=>`?), but this doesn't arise in practice.

## ADR-007: Module-level environment isolation in the compiler

**Decision**: Each module is type-checked in its own scope. Imports from other modules are resolved before the importing module is checked, with each module's public exports available as a `ModuleSignature`.

**Rationale**: Modules must not pollute each other's namespaces. The compiler uses a module cache keyed by source hash so unchanged modules are not re-checked.

**Consequence**: Circular imports within a single init chain are detected at compile time. Each module's checked `TypedModule` is cached and reused by all importers.

## ADR-008: Stdlib functions as thin Lin wrappers over runtime intrinsics

**Decision**: String, array, object, and IO operations are implemented as C-ABI functions in `lin-runtime` (e.g. `lin_string_trim`, `lin_fs_read_file`) and declared in stdlib `.lin` files via `import foreign "lin-runtime"`. The `.lin` files provide the public API surface.

**Rationale**: String/IO manipulation requires Rust code. The .lin wrapper layer keeps the user-facing API in Lin, making stdlib readable and testable in the same language. The compiler recognises `"lin-runtime"` as a reserved path and always links the runtime archive.

**Consequence**: The stdlib is a mix of pure-Lin logic and thin `lin-runtime` wrappers. Adding a new runtime function requires both a `#[no_mangle] pub unsafe extern "C" fn lin_xxx` in `lin-runtime/src/` and an exported wrapper in the appropriate `stdlib/*.lin` file.

**Extends to all IO.** This pattern extends to all IO: filesystem, HTTP client, and server operations are likewise implemented as `#[no_mangle] pub unsafe extern "C"` functions in `lin-runtime` (`lin_io_read_line`, `lin_fs_read_file`, `lin_http_fetch`, …) and exposed through thin `.lin` modules (`std/io`, `std/fs`, `std/http`, `std/server`) registered via `include_str!`. All IO is synchronous on the calling thread (run in the background via `async`/`threadPool`); the `lin_*` symbols stay implementation details behind the clean wrapper API, and higher-level helpers like `fetchJson`/`postJson`/`parseBody` are written in Lin.

## ADR-009: Multi-line if/then/else syntax

**Decision**: `then` always appears on the condition line (or the last continuation line of the condition). The body follows on an indented block (INDENT … DEDENT). `else` appears at the same indent level as `if`. The parser does not consume any INDENT before `then` — it simply expects `then` after the condition expression.

**Rationale**: Placing `then` at the end of the condition line is clearer and more consistent with how block-opening keywords work in other languages. The old approach of allowing `then` on its own indented line required the parser to tentatively consume an INDENT token before `then`, then emit a corresponding DEDENT, making the grammar more complex with three special-case DEDENT guards. The new rule is simpler: condition, `then`, body block, `else` at original indent, else body.

**Consequence**: All spec-defined if layouts (single-line, multi-line with block body, multi-line with inline body) parse correctly. Condition continuation lines with `&&`/`||` end with `then` on the last continuation line. The `then_indented` tracking variable and its three associated DEDENT guards have been removed from `parse_if_expr`.

## ADR-010: Postfix suppression after DEDENT, and line-leading `[`/`(` as a new statement

**Decision**: The parser's postfix expression loop (`[` and `(`) is suppressed when the immediately preceding consumed token was a DEDENT. Dot-chaining (`.`) is still allowed (it handles cross-line chaining via a separate lookahead mechanism).

**Rationale**: After a block-bodied function expression like `() => \n  42`, the lexer produces `... IntLit(42) Newline Dedent LBracket ...` — the inner block's `skip_newlines` consumes the Newline, so after the Dedent is consumed, no Newline separates the function from the next line's `[`. Without this guard, `[x]` at the outer block level is incorrectly parsed as index access on the function expression.

**Consequence**: Array/object literals at block level after indented function definitions parse correctly as separate expressions. Same-line index access (`f()[0]`) still works because no DEDENT intervenes.

**Supersedes/absorbs the duplicate ADR-028 ("line-leading `[`/`(` is a new statement").** The same intent applies where the boundary is a *suppressed newline* rather than a DEDENT: inside an inline lambda body (`() => ...` with no INDENT, parsed by `parse_inline_block`), `()`/`[]`/`{}` suppress newline tokens (ADR-003), so the postfix loop would otherwise read `expr \n [ ... ]` as `expr[...]`. The lexer records a per-token `newline_before` flag (set by scanning the gap between token spans), and `parse_postfix_expr` suppresses the `LBracket`/`LParen` arms when `at_line_start()` is true. This lets a multi-statement inline body return an array literal on its own line (`val xs = f(); push(xs, y); [ expect(...).toBe(...) ]`) instead of gluing it as an index. The postfix `.` arm is not gated, so same-line indexing and continuation dot-chains are unaffected.

## ADR-011: Inline block parsing for lambda bodies inside parentheses

**Decision**: `parse_function_body` always delegates to `parse_inline_block` when there is no `Indent` token ahead. `parse_inline_block` collects statements until it sees `Newline`, `)`, `]`, `}`, `,`, `Dedent`, or EOF, then returns either the single expression or an `Expr::Block` wrapping all collected statements.

**Rationale**: Inside parentheses, brackets, or braces, the lexer suppresses all INDENT/DEDENT and Newline tokens (ADR-003), so `parse_expr_or_block` cannot detect a multi-statement body. At top level, Newline tokens are present and `parse_inline_block` breaks on them, making it behave identically to `parse_expr` for the single-expression case. The break conditions `]` and `}` prevent over-consuming array and object literal contents. `Comma` ensures argument-list lambdas (e.g. `iter(() => 0, i => i + 1)`) parse correctly.

The earlier version used `val`/`var` as the trigger for multi-statement inline bodies. That was too narrow — bare expression side-effects (calls to `print`, `writeFile`, etc.) were silently dropped, leaving only the first expression evaluated.

**Consequence**: Bare side-effect sequences work in both inline and indented lambda bodies:

```txt
[1, 2, 3].for(x =>
  print("before")    // executed
  print(toString(x)) // executed
)

val myFunc = () =>
  print("first")     // executed
  print("second")    // executed
  42                 // return value
```

## ADR-012: Forward references between top-level functions via mutable cells

**Decision**: Before evaluating a module's statements, a pre-scan registers all `val name = (...) => ...` bindings (function expressions with named pattern) as mutable cells holding `Null`. During evaluation, each function's closure captures the environment containing these cells. When the actual definition is reached, the cell is updated with the real function value.

**Rationale**: The spec (§6.3) expects mutual recursion between top-level functions. Without forward declaration, functions must be defined before use, which prevents mutual recursion and requires careful ordering. The mutable-cell approach solves this without changing evaluation semantics — a function that calls another function reads the cell at call time, by which point the definition has been evaluated.

**Consequence**: Forward references work between functions (e.g., `isEven` calling `isOdd` and vice versa). However, eager top-level evaluation that *immediately* calls a forward-referenced function (before its definition is evaluated) will still fail with "Cannot call value of type Null". This is inherent to sequential evaluation and matches the behavior of languages like JavaScript (`let` before initialization).

**Absorbs the codegen forward-reference + function-identity work.** The same forward-reference mechanism is realised in codegen, where it also establishes *function identity*. (1) Before compiling any top-level function body, `compile_module` pre-scans all `Val` statements and LLVM-declares any function whose value is a named `Function`, storing them in `global_fn_slots`; bodies are compiled in a second pass so sibling functions can call each other. (2) The binding name is propagated onto `TypedExpr::Function { name }` by the checker when a `val` pattern is a plain identifier, so the codegen emits a named LLVM function (`@factorial`, not `@__closure_0`), enables `global_fn_slots` lookup for direct calls, and sets `current_function` for tail-call detection (which feeds the TCO loop transform, ADR-016).

## ADR-013: User module loading from filesystem

**Decision**: When an import path does not match a `std/` prefix, the interpreter resolves it relative to the importing file's directory by appending `.lin` to the path.

**Rationale**: Multi-file programs need to import user-defined modules. The resolution strategy mirrors Node.js-style relative imports without requiring a leading `./` — the `std/` prefix is the only special case, everything else is relative.

**Consequence**: `import { x } from "lib/math"` in `examples/main.lin` loads `examples/lib/math.lin`. Absolute paths and `..` traversal work naturally via the filesystem.

## ADR-014: `Number` as a numerically-bounded generic parameter

`Number` is a **numerically-bounded, monomorphized generic type parameter** with **zero runtime
cost**. (An earlier design modelled it as the union `Int8 | … | Float64` with a runtime tagged
representation in parameter position; that was measured ~3.6× slower than concrete `Int32` and is
superseded by the bounded-generic model below.)

**Decision**: A parameter (or return) annotated `Number` is sugar for an implicit, numerically-constrained
type variable — conceptually `<T: numeric>(x: T)`. Each occurrence mints its OWN fresh bounded
type-var (so `(a: Number, b: Number)` lets `a` and `b` specialize to different families
independently). The function body type-checks because the bound guarantees a numeric family, so
arithmetic on a `Number`-typed operand is permitted; the operator's result type IS the bounded var,
so it flows through. At each call site the concrete family flows in from the argument, and Lin's
existing single-module **monomorphization** (`crates/lin-ir/src/monomorphize.rs`) materializes a
specialized copy (`isEven$Int32`, `isEven$Float64`) compiled to native unboxed ops. A genuinely
non-numeric argument (`String`/`Bool`/`Object`/array) is rejected at the call site with
"expected a numeric type (Number)". A dynamic `AnyVal` value IS accepted (see **§AnyVal** below).

**Rationale**: We measured the boxed-union representation at ~3.6× slower than concrete `Int32`
(every op a tagged `lin_tagged_arith` over heap-boxed operands). The bounded-generic model is the
Rust/Swift approach: the *compile-time guarantee* ("this is a number") is decoupled from the
*runtime representation* (always a concrete family at each specialization). It reuses the
monomorphization machinery that already specializes `<T>` functions, so it adds a constraint table
and a call-site bound check rather than a new type relation or a new runtime kind. We verified the
emitted LLVM: `isEven$Float64` is a bare `frem`+`fcmp`, `isEven$Int32` a bare `srem`+`icmp` — no
`lin_tagged_arith`, no `lin_box_*`/`lin_unbox_*` per op. A 50M-iteration benchmark with a statically
concrete loop variable runs at **1.0×** of the hand-annotated `Int32` version (2.70s vs 2.72s).

**Implementation**: `lin-check` carries a `numeric_tvs: HashSet<u32>` constraint table on the
`Checker`. `resolve_type_with_number[_in]` (in `checker/function.rs`) lowers each `Number`
parameter occurrence — including nested forms like `Number[]` and `(Number) => Number` — to a fresh
quantified generic TypeVar (≥9001) recorded in that table; `forward_declare_functions` and both
`infer_function`/`infer_function_with_hints` use it so the call-driving signature and the body
agree. `infer_binary_op` (`checker/ops.rs`) makes a bounded-var operand drive the result type so it
survives substitution. The call-site numeric bound is enforced in `checker/call.rs` (both the direct
and dot-call paths). `lin-codegen/src/codegen/arith.rs` widens a mixed int/float `Mod` (so a
`Number`→Float64 specialization lowers `x % 2` to `frem`). A bare `Number` RETURN is special-cased:
it can't be pinned from arguments, so the body's (numeric, bound-guaranteed) type is surfaced as the
function's return and the body is checked numeric.

**Nested `Number` (`Number[]`, callbacks).** `resolve_type_with_number_in` recurses into Array,
FixedArray, Union, Function-param/return, and Object-field positions, so every `Number` occurrence
anywhere in an annotation mints its own bounded var — `(xs: Number[])` lowers to
`Array(TypeVar)`. For a `Number[]` argument the element var is pinned from the literal's element
family at the call site (homogeneous array → one shared element family). To make a combinator
callback over such an array specialize, two checker tweaks (`infer_function_with_hints`): (1) a bare
`Number` lambda PARAMETER whose expected type (from the enclosing combinator, e.g. `.map`'s callback
param = the receiver element) is itself a numeric-bounded var REUSES that var instead of minting a
fresh independent one — tying the callback's family to the array element it consumes; (2) a lambda
whose body type is a numeric-bounded var is surfaced as the lambda's RETURN (not erased to the
combinator's free `U` slot), so the call site pins `U` and the outer `(xs: Number[]) => xs.map(…)`
return is inferred. Result: `f([1,2,3])` ⇒ `f$Int32` native `mul i32`, `f([1.5,2.5])` ⇒ Float64.
A `Number` in a **higher-order function-typed parameter** (`(f: (Number) => Number, …)`) still
cannot be inferred at the call site — that is the SAME monomorphization-inference gap an explicit
`<T>` callback param hits (`<T>(f: (T) => T, x: T)` fails identically), not Number-specific; the call
reports the generic "cannot infer a concrete type for the type parameter(s)" error. Use a concrete
numeric family in that position.

**Mixed families in ONE call** of a `Number`-returning function (e.g.
`(a: Number, b: Number) => a + b` at `add(10, 2.5)`) **are supported**. Each `Number` is its own
bounded var, so the call monomorphizes to `add$Int32_Float64` and the arithmetic result is
**re-widened at monomorphization time** to exactly the family the concrete `(a: Int32, b: Float64)`
equivalent produces (`Float64` here, value `12.5`). `add(10, 2)` stays `Int` (both args `Int32`),
`add(1.5, 2.5)` is `Float64` — identical to the concrete-param widening rule. The emitted spec is
native (`sitofp`+`fadd`+`ret double`), no boxing. `infer_binary_op` records an arithmetic op over a
bounded var with the bounded var as its result type (so it survives substitution), but when two
DISTINCT bounded vars feed one op, that single recorded var would freeze to the FIRST family under
plain `subst_type`. So `lin-ir::monomorphize::subst_expr` re-derives an arithmetic op's result type
from its now-concrete operands via `widen_numeric` AFTER substitution, and re-syncs both the
specialized function's `ret_type` and the call's recorded result type to the body's widened tail
type (so the spec signature and the call site agree). Before this fix the result slot stayed `Int32`
while codegen emitted a `double` → the `lin_box_int32(double)` / `ret double`-vs-`i32` ABI crash;
the earlier reject in `checker/call.rs` was a workaround that is now removed.

**§AnyVal: an `AnyVal` value is ACCEPTED at a `Number` parameter** (direct OR projected), consistent with
the existing `AnyVal → Int32` scalar coercion gap (ADR-032). It monomorphizes the bounded var to the
default **`Int32`** family and unboxes **unchecked** — an `AnyVal` holding a non-integer number unboxes
as garbage, exactly the same accepted, documented unsoundness as `val n: Int32 = jsonValue` today.
The safe path for validated extraction is `Int32.fromJson(v)` (ADR-031), which range-checks and
returns `T | Error`. This replaces an earlier inconsistency: a DIRECT `AnyVal` argument
(`val x: AnyVal = 42`, the bare `TypeVar(u32::MAX)` marker) was REJECTED while an `AnyVal` PROJECTION
(`config["count"]`, a fresh inference var) slipped past the call-site bound guard and ran — so the
same value produced a compile error or a result depending only on whether it was indexed. Both now
compile and produce the SAME answer. Mechanically: (1) `arg_satisfies_numeric_bound`
(`checker/call.rs`) accepts ANY `TypeVar`, including the `u32::MAX` AnyVal wildcard (it previously
excluded it); (2) the `Number` var unifies against the AnyVal arg's wildcard type and
`lin-ir::monomorphize` binds it to the wildcard, minting a `$AnyVal`-named spec whose param is a boxed
`ptr` unboxed as `Int32`; (3) for a `Number`-RETURNING body over a AnyVal operand (`x * 3`), the
arithmetic op's result and the spec/return type are re-derived to the concrete unboxed family
(`Int32`) — mirroring the IR's unbox-to-concrete-operand behaviour — so the spec signature
(`define i32 triple$AnyVal`) matches the native scalar it returns instead of a stale boxed `ptr` (the
historical `triple$AnyVal` codegen crash), and the call site re-coerces (boxes) the scalar back to the
`AnyVal` the surrounding context expects.

**Consequence / limitations** (first cut):
- **Validated dynamic numerics use `fromJson`.** A `AnyVal` value passed to a `Number` parameter is
  accepted (§AnyVal above) but decoded as `Int32` with an unchecked unbox; for a range-checked decode
  to a specific family use `Int32.fromJson(v)` etc. We do NOT promote an `AnyVal` `Number` argument to a
  boxed slow path — it specializes to the concrete `Int32` family like every other argument.
- `Number` is no longer part of the structural definition of `AnyVal` (it never resolved to a union).
- **Nested `Number` works** for `Number[]` and combinator callbacks over it (see the implementation
  note above) — `(xs: Number[]) => xs.map((v: Number) => v*2)` specializes and runs natively.
- A `Number` in a **higher-order function-typed parameter** (`(f: (Number) => Number, x: Number)`)
  can't be inferred at the call site — the shared generic-callback inference gap (an explicit `<T>`
  callback param fails identically); use a concrete numeric family there.
- A `Number` nested inside a `<…>` GENERIC type ARGUMENT (`Iterator<Number>`) is still not lowered
  to a bounded var (`resolve_type_with_number_in` recurses into structural forms — Array, Function,
  Object — but defers a `<…>`-application's args to the standard resolver where `Number` is unknown).
- **`Number` is a parameter/return CONSTRAINT, not a value type.** It only lowers to a bounded var in
  a function signature; in a binding position (`val total: Number = 0`) it has no concrete
  representation. `resolve.rs` special-cases this with a guidance error — *"`Number` is a parameter
  constraint, not a value type; … annotate this binding with a concrete numeric family such as
  `Int32` or `Float64`."* — rather than the misleading bare "Unknown type 'Number'". A binding has a
  concrete initializer, so it already has a concrete family; name it.

## ADR-015: Unboxed primitive value representation in LLVM IR

**Decision**: Numeric and boolean types are represented as bare LLVM primitives: `Int32` → `i32`, `Float64` → `double`, `Bool` → `i1`. Strings are represented as `ptr` to a heap-allocated `LinString` struct (refcount + len + bytes). Closures are represented as `ptr` to a `{ fn_ptr, env_ptr }` struct. Union types use a heap-allocated tagged representation.

**Rationale**: The type checker produces `TypedIR` with a concrete `Type` for every expression. This means we know at compile time whether a value is `i32` or `f64`, enabling LLVM to treat them as first-class register-width values rather than tagged `Value` boxes. The performance difference versus a tree-walking interpreter (which boxes everything in a `Value` enum) is typically 50–200×. Strings cannot be unboxed (variable-length), so they remain as pointers.

**Consequence**: No boxing for arithmetic, comparisons, boolean operations, or function calls on primitive types. LLVM's optimizer can treat these as register values and apply standard scalar optimizations. Union types and unknown-typed values (TypeVar) fall back to pointer representation.

## ADR-016: TCO via alloca/loop transform (not trampoline)

**Decision**: Tail-recursive functions are compiled using the "loop transform": parameters are stored in `alloca` slots, the function body is wrapped in a `tco_loop` basic block, and tail self-calls store updated argument values into the alloca slots and branch back to `tco_loop` rather than making a recursive call.

**Rationale**: The alloca/loop approach produces standard LLVM IR that LLVM's optimizer understands — it can apply `mem2reg` to promote the alloca slots to phi nodes, yielding optimal machine code. A trampoline approach (returning a thunk and looping externally) requires a heap allocation per tail call and more complex call-site machinery. The loop transform produces a native loop with no allocation overhead.

**Consequence**: Tail self-calls are identified by `is_tail: bool` in `TypedExpr::Call`, set by the checker when the call is in tail position and the callee is the current function. Non-tail recursive calls and mutual recursion still use normal stack frames. `mem2reg` (run as part of `default<O2>`) eliminates all alloca slots from the final machine code. The spec (§28.3) requires direct self-recursive tail calls to run in constant stack space; mutual tail recursion is not optimised.

**Supersedes an earlier interpreter trampoline.** An earlier design described a `TailResult`/`eval_tail_expr` trampoline in a tree-walking interpreter. That interpreter no longer exists in the codebase — TCO is now realised entirely in codegen by the alloca/loop transform above, which supersedes it.

## ADR-017: Runtime library as a static archive linked into every binary

**Decision**: `lin-runtime` is compiled as a Rust `staticlib` (`crate-type = ["staticlib", "rlib"]`) that provides C-ABI functions (`lin_print`, `lin_string_concat`, `lin_int_to_string`, `lin_array_alloc`, `lin_panic`, etc.). The compile pipeline locates the `.a` file and passes it to the system linker (`cc`) alongside the LLVM-emitted `.o` file.

**Rationale**: LLVM IR cannot express Rust-level operations like `write!` or `alloc::alloc`. The runtime provides these as well-known C symbols that LLVM IR can `declare` and call. A static archive avoids a runtime shared-library dependency on deployed binaries. Using the Rust `staticlib` crate type ensures `rustc` links in all needed Rust stdlib code (allocator, panic handler, etc.).

**Consequence**: Compiled Lin binaries are self-contained: they link against `libc` (via `cc`) plus the runtime `.a`, with no Lin-specific shared libraries required. The runtime is small (~10KB stripped) since it only contains the functions LLVM IR references.

## ADR-018: Closure capture analysis via scope depth tracking

**Decision**: Capture analysis is performed inline during type-checking. When `infer_function` is entered, the current scope depth is pushed onto `function_scope_depths`. During `LocalGet` inference, if the variable's scope depth is less than the innermost function's entry depth, it is recorded as a capture in `capture_stack`. The captures are sorted by `outer_slot` for deterministic codegen.

**Rationale**: A separate capture-analysis pass would need to traverse the typed IR a second time. Doing it inline avoids this while the scope information is naturally available. Scope depth (not slot number) is the right discriminant: variables from the current function's scope are parameters/locals; variables from outer scopes are captures. Stable sorting by slot ensures codegen produces deterministic env struct layouts.

**Consequence**: Closures that capture variables now correctly carry a `captures: Vec<Capture>` list in `TypedExpr::Function`. The codegen heap-allocates environment structs for captured variables and packs `{fn_ptr, env_ptr}` closure values on the heap (not the stack) to support closures that outlive their creating scope.

## ADR-019: Iterator representation as heap-allocated struct; inline for-loop codegen

**Decision**: `range(a, b)` returns a heap-allocated `{i32 start, i32 end}` struct. `for(iterable, body)` is compiled to an inline LLVM loop: for arrays, an i64 index loop with `lin_array_get` element access; for `Iterator<Int32>` (range result), a counted `i32` loop. The `body` closure is inlined — the codegen recognizes `TypedExpr::Function` and `TypedExpr::LocalGet` to avoid creating/calling a closure struct when the body is a literal lambda.

**Rationale**: General iterators need function-pointer dispatch. For the common `range(...).for(i => ...)` pattern, generating a direct counted loop is equivalent to a C `for` loop with no overhead. Array iteration avoids boxing by loading `LinArrayElem.payload` directly. `TypeVar` substitution was added to `infer_call` and `infer_dot_call` to propagate the element type into the body lambda's parameter when the `for` intrinsic's parameter types use `TypeVar`.

**Consequence**: `range(0, n).for(i => ...)` and `arr.for(x => ...)` compile to native loops. The `iter` intrinsic is supported but `map`/`filter`/`reduce` are not yet compiled (runtime panic). Bidirectional type checking was extended (`check_expr` now guides function argument inference using expected parameter types from the call site).

## ADR-020: Concurrency via OS threads — *folded into ADR-028*

> **Folded into ADR-028 (2026 rationalisation).** This recorded the original
> interpreter-era thread model (`Arc<Mutex<PromiseState>>` promises and a JSON
> bridge that deep-copied `Value`'s `Rc<RefCell<…>>` graphs across threads). That
> interpreter no longer exists. The current model — real OS threads, blocking
> `await`, transferable-only boundary values, and copy-by-default RC — is
> **ADR-028**; the surface semantics are specified in `SPECIFICATION.md` §24
> (array-of-thunks fork/join is §24.3 `parallel`).

## ADR-021: FFI via `import foreign` and LLVM `declare`

**Decision**: Foreign function imports use `import foreign "<path>"` followed by an indented block of `val name: Type` declarations. The `foreign` keyword is added to the lexer; the parser reuses the existing indented-block machinery; the AST node is `Stmt::ForeignImport { path, bindings }`. The compiler emits an LLVM `declare` for each binding using the C-ABI type mapping, and library paths collected from `ForeignImport` nodes are passed to the linker step in `lin-compile`. `import foreign "lin-runtime"` is a special reserved path that is always linked and skips normal FFI type validation.

**Rationale**: Reusing `import` as the outer keyword makes foreign imports visually consistent with regular imports; the `foreign` keyword distinguishes them without a separate statement form, and the indented block mirrors function-body parsing (ADR-011). LLVM IR's `declare` is the correct mechanism for external C symbol resolution, and keeping library-path collection in the AST means `lin-compile` can drive the linker without a separate manifest.

**Consequence**: FFI requires `lin build`. The token `foreign` is now a reserved keyword. End-to-end FFI tests compile a C library to `.a` and call it from Lin via `lin build`. The type checker validates that foreign binding types are legal FFI types (numeric, Boolean, Null, or String).

**Absorbs the FFI syntax + call-site validation work.** Two earlier records are folded in here: one recorded the `import foreign "<path>"` syntax + indented-type-block AST shape (now in the Decision above); the other recorded that the checker validates *arity and types* at every foreign call site against the declared `(params) => ret` signature, so `add(1)` against a 2-param `add` is a compile-time arity error rather than a link- or run-time failure.

## ADR-022: `async` var-capture check via global slot tracking

**Decision**: The type checker rejects `async(f)` and `pool.async(f)` calls where the thunk `f` directly references any mutable `var` binding (either captured from a non-global outer scope, or referencing a global `var` from within the thunk body).

Implementation:
- `Checker` gains a `mutable_global_slots: HashMap<usize, String>` field, populated whenever a `Stmt::Var` is processed at global scope (when `function_scope_depths` is empty).
- `first_mutable_capture(expr, mutable_globals)` checks a `TypedExpr::Function` for: (a) any `Capture` where `is_mutable == true`; (b) any `LocalGet` in the body that references a slot in `mutable_global_slots`. Body scanning does not recurse into nested `Function` nodes (inner lambdas have their own capture check when their own `async` call is analysed).
- In `infer_call`, after building `typed_args`, if `func == Ident("async")`, every thunk argument is checked. Same check on the thunk args of `infer_dot_call` when `method == "async"`.
- The check also registers the concurrency builtins (`async`, `await`, `parallel`, `race`, `timeout`, `retry`, `threadPool`, `worker`) as intrinsics in `register_intrinsics()` using `TypeVar`-based signatures, so they resolve instead of producing "Undefined variable" errors.

**Rationale**: Sharing mutable state across OS threads without synchronisation leads to data races. Lin's `var` is captured by `Rc<RefCell<Value>>` in the interpreter and by pointer in the compiler — neither is `Send`. The spec (§24.2) requires a compile-time error. Global vars are not recorded as "captures" (they're accessed directly via `LocalGet` with slot from global env), so a two-pronged check is needed.

**Consequence**: `async(() => counter = counter + 1)` where `counter` is a `var` produces a compile-time error with a help message suggesting snapshot capture. `async(() => message)` where `message` is a `val` is allowed. (ADR-144 extends this: any function that runs on another thread, including one reached through calls, may not use a module-level `var` or a non-frozen module-level aggregate.)

**Values reachable from a module global use atomic refcounts in threaded programs (#673).** A top-level `val` can be read by every thread, and ordinary refcounts are non-atomic. In a program that calls a thread-spawning intrinsic (`Intrinsic::spawns_threads`), the graph of each top-level `val` is promoted once to *shared*: its refcount word becomes `SHARED_FLAG | count` (`0xC000_0000 | count`) and every retain and release of it is atomic. Frozen values keep the exact word `0x8000_0000` and are never written; a plain count is positive, so the hot path of a retain or release is one signed test and the shared path is a cold atomic. Imported modules promote after their once-guarded initialiser, the entry module promotes each `val` as it is stored, and a value stored into a shared map, array or record later (`registry[k] = v`, `items.push(v)`, a field write, including a new string key) is promoted on the way in, so everything reachable from a global is shared. `frozen()` walks a shared graph again and makes it immutable. Shared values are freed when their count reaches zero, so overwriting a value in a global container does not leak. Strings and closures reached from a global are promoted too, so overwritten ones are freed. Worker transfer deep-copies a shared graph like any other writable one (share-nothing, ADR-028); only frozen values are shared by reference.

**Two runtime archives.** The atomic paths cost about 4% on single-threaded code that does heavy runtime refcounting (the inlining of the runtime's release helpers shifts), so they exist only in a second flavour of the same sources: `lin-runtime-shared` (`liblin_runtime_shared.a`, feature `shared-rc`). `lin build` links it only when the program contains a thread-spawning intrinsic call; every other program links `liblin_runtime.a`, which has no shared paths. The bundled toolchain, release tarballs, the VSIX, `install.sh`, the leak-count and ASan runtimes ship and build both. A threaded program refuses to link against a missing shared archive rather than fall back to the plain one.

**Limits**: mutating a shared aggregate from several threads is still unsynchronised, and because a displaced value is now freed, an unlocked read that races a concurrent overwrite of the same slot can read freed memory (it was already a data race), and a promotion missed on some store path is a data race on that value (never a use-after-free for copy, adopt or transfer, because counts are atomic).

## ADR-023: Optional `else` in `if` expressions — implicit `else null`

**Decision**: The `else` branch of an `if` expression is optional. When omitted, the parser synthesizes `Expr::NullLit` at the `if` expression's span as the implicit else branch. The type checker then unions the then-branch type with `Null`, yielding `T | Null` as the expression's type.

**Rationale**: Side-effect-only patterns like `if cond then push(arr, item)` are idiomatic and common in the stdlib. Requiring `else null` is pure noise in these cases — the intent is clear and the result is always discarded. The `else null` pattern also appeared in predicate-style code (`if found == null && f(item) then found = item else null`) where the explicit null was a placeholder with no meaning. Synthesizing `NullLit` at parse time means the AST shape is unchanged — no `Option<Box<Expr>>` needed in `Expr::If` or anywhere downstream.

**Consequence**: The result type widens to `T | Null` when `else` is absent. Code that uses the result of an `else`-less `if` without handling the `Null` case will pass type-checking silently (the union just grows). This is an acceptable tradeoff: the common case (result discarded) gets cleaner syntax, and the footgun (accidentally using a `T | Null` result as `T`) is the same class of error already present whenever any function returns `Null`.

## ADR-024: Memory management — deterministic reference counting, cycles are user responsibility

**Decision**: Lin uses deterministic reference counting (RC) for all heap-allocated values (strings, arrays, records, maps, closures). RC operations are inserted by the compiler; the runtime provides `lin_string_release`, `lin_array_release`, `lin_map_release` (open objects/maps), the sealed-record and sum-node releasers, and `lin_closure_release`. Release functions recurse into heap-typed elements/values so that nested structures are freed correctly. Reference cycles between heap objects are **not** detected and will leak — this is a documented limitation. (See `docs/MEMORY_MANAGEMENT.md` for the current heap representations and releasers; the original `LinObject`/`lin_object_release` were removed in the representation reset, ADR-069.)

**Rationale**: RC is deterministic (no GC pauses), predictable, and systems-friendly. The Perceus approach (Reinking et al., PLDI 2021, used in Koka and Lean 4) shows that compile-time linearity analysis can elide most RC operations, making the overhead negligible for common functional-style code. Cycle detection requires either programmer annotations (`Weak<T>`, as in Swift/Rust) or a runtime trial-deletion pass (as in Nim ORC). Both add complexity. Cycles are uncommon in the data pipeline / request handler patterns Lin targets. The tradeoff is acceptable: correctness for acyclic data (the common case), documentation for the cycle edge case.

**Consequence**: Programs must not create reference cycles between long-lived heap objects if they care about memory usage. The typical fix is to break cycles by setting a field to `Null` before the data becomes unreachable. Future work: `Weak<T>` type (Option B) or ORC-style trial deletion (Option C) can be layered on top without changing the base RC contract.

## ADR-025: Formatter preserves comments

**Decision**: The `lin fmt` formatter (`lin-parse/src/formatter.rs`) preserves `//` line comments (Lin's only comment form). The lexer no longer discards comments: `skip_line_comment` records each one as a `Comment { span, text, own_line }` on a side channel exposed by `Lexer::comments()`, **without** changing the token stream (same kinds, `newline_before` flags, and span lengths — proven by `lin-lex` unit tests). The CLI (`lin-parse::Formatter::with_comments(source, comments)`) reattaches each comment to an AST anchor and re-emits it.

**Rationale**: A `fmt --check` CI gate is unusable if formatting erases the ~1040 comment lines across the stdlib. The chosen design is a span-based reattachment pass, constrained to be idempotent and lossless rather than "heuristic and fragile": comments attach only to a fixed, well-defined set of anchors (every statement in a statement-list slot, every block tail, and each single-expression function body), and the attachment rule is deterministic. The token stream is left untouched (side channel), so no parser/checker/LSP consumer is affected.

**Mechanics**: Own-line comments attach as **leading** lines to the first anchor that starts after them (or dangle at EOF). Trailing comments (code precedes them on the line) attach to the closest anchor lying **entirely on the same source line**; a single-expression function body that is itself control flow (`if`/`match`) is excluded from trailing attachment because its recorded span is a single token and it renders multi-line. A trailing comment with no single-line anchor is demoted to a leading own-line comment of the next anchor (lossless, deterministic). Text is right-trimmed at capture; leading comments sit at the anchor's indentation; trailing comments sit exactly one space after the code.

**Consequence**: `lin fmt` round-trips comments and is idempotent over the whole `stdlib/` + `examples/` corpus with zero comment loss. The one documented imprecision: comments that trail expressions deep inside a multi-line `if`/`match` chain (which have no anchor of their own — only statements, tails, and function bodies are anchors) are hoisted to own-line comments after the enclosing construct rather than staying inline. They are preserved, just repositioned. Example: the per-branch `// q: left +` comments in `examples/raspberry-controller/main.lin` become a block of own-line comments after `applyKey`.

**Addendum (#288): comments inside type bodies and object literals.** Two more anchor kinds. (1) Each field of an object literal the author wrote across several source lines is an anchor (key start .. value end), so leading comments render above the field and a trailing comment after the field's comma; a field comment forces the multi-line layout. One-line object literals stay un-anchored (they may render inline, which has no room for a field comment). (2) A top-level `type X = { ... }` body has no per-field spans, so its depth-1 comments are claimed up front (`claim_type_object_comments`) and placed by scanning the source for each field's start; the body then renders one field per line. A type body with a comment inside a nested `{}`/`[]`/`()` is left to the generic pass (comments preserved but hoisted after the declaration, as before).

## ADR-026: Default argument values — trailing-comma inversion + per-arity adapters

**Decision**: A parameter may carry a default value (`(a: Int32, b: Int32 = a + 1)`). Optional parameters must be last. Because Lin already gives "supply fewer arguments than declared" a meaning — left-to-right partial application (spec §15.2) — and default values want the *same* call shape to mean "call now, fill the rest from defaults", the two are disambiguated at the call site by an **explicit trailing comma**: `f(x,)` partially applies; `f(x)` is a complete call that fills any omitted trailing defaults (and is an error if an omitted parameter has no default). This inverts the previous rule, where bare under-application curried. `Type::Function` gains a `required: usize` field (count of non-defaulted leading params), excluded from structural compatibility but serialized into module signatures so importers can check arity. Defaults are filled by the **defining** module, not the caller: for a function with optional params, lowering synthesizes one **adapter** per shortfall arity (`f$default{k}`) that binds the omitted parameters to their default expressions and calls the real function. Static calls (direct, dot, imported-by-symbol) route to the adapter by name/id. For the first-class-value path (`val g = f; g(x)`), each default-bearing function gets a static **descriptor** (`{ total, required, entries[] }` of boxed-ABI wrappers) stored at closure offset 32; an indirect under-arity call dispatches through it. The closure struct grew from 32 to 40 bytes (all closures, uniformly, so the runtime frees a single fixed layout); the descriptor is a never-freed static global.

**Rationale**: Synthesizing adapters as `TypedExpr::Function` and lowering them through the normal function path means RC, coercion, and earlier-parameter/chained default references (`(a, b = a + 1, c = b + 1)`) all work for free — defaults are just ordinary expressions evaluated in a scope where the preceding parameters are bound. Filling defaults in the defining module (rather than serializing default *expressions* into `.sig` files for callers to inline) keeps signatures small and makes cross-module defaults work by symbol reference. The trailing-comma marker resolves the currying/default-fill ambiguity at the exact site where intent lives, with zero new tokens. Putting `required` in `Type::Function` but excluding it from compatibility means default-ness never blocks an assignment or argument match — a `(Int32, Int32) => Int32` value is interchangeable whether or not its second parameter had a default.

**Consequence**: Existing code that relied on bare under-application to curry (e.g. `add(10)`) must add a trailing comma (`add(10,)`); within this repo only one example needed migration. The closure ABI change (32→40 bytes) touches every closure allocation site and `lin_closure_release`; all are updated together. A self-recursive *default-fill* tail call cannot use the TCO fast path (it targets a different-arity adapter), so it lowers as an ordinary call. Implementing the indirect path surfaced and fixed a pre-existing bug in the boxed-ABI wrapper: it inferred the Lin return type from the LLVM return kind and treated every pointer return as already-boxed AnyVal, so a function value returning a raw `String`/`Array`/`Object` crashed the indirect caller (which unboxes); the wrapper now takes the real Lin return type and boxes correctly.

## ADR-027: All call paths must coerce arguments to parameter types

**Decision**: Every call-lowering path in `lower_call` (`lin-ir/src/lower.rs`) coerces each argument to the callee's declared parameter type via `lower_call_arg` (which boxes a concrete value to `AnyVal`/`TaggedVal*` when the parameter is union/AnyVal) and retains heap arguments via `retain_call_arg`. This includes the fallback **indirect-call path** — a call through a closure *value* (`val f = ...; f(x)`, a closure passed as a parameter, or any non-statically-resolved callee) — which previously lowered its arguments with a bare `lower_expr` and no coercion.

**Rationale**: Lin's uniform closure ABI passes `AnyVal` parameters as boxed `TaggedVal*`. The named-function and imported-function paths already box concrete arguments (an `Array`, `Object`, or scalar) to match an `AnyVal` parameter; the indirect path is just another way to reach the same ABI and must follow the same rule. The callee's parameter types are read from the callee expression's `Type::Function` signature, identically to the other paths.

**Consequence**: Fixes silent data corruption — before this, an `Array` (or any heap value) passed to an `AnyVal`-typed closure parameter reached the callee as a raw `LinArray*` instead of a boxed `TaggedVal*`. The callee read its tag/payload from garbage, so the value behaved as a different (or empty) object and *mutations through it were lost* (e.g. `push` into an accumulator passed to a stored closure left the original array empty). This is the argument-side analog of the return-side boxing bug noted in ADR-026; together they make the first-class-function/closure path representation-correct for all heap types. Regression: `test_array_passed_to_closure_value_mutates` in `crates/lin/tests/integration.rs`.

## ADR-028: Async concurrency — copy-by-default RC, catchable faults at the thread boundary

**Decision**: Turning the synchronous async stub into real OS-thread concurrency (spec §24) is gated on three model decisions, locked in here (the as-built surface and semantics are specified in `docs/SPECIFICATION.md` §24):

1. **RC under threads = Option C (transfer by deep copy) by default, plus two opt-in shared types `Shared<T>` and `Frozen<T>`.** Refcounts stay non-atomic on the single-threaded hot path. Values crossing a thread boundary (a thunk's captured env, and the transferable result returned through a promise) are **deep-copied** so each thread owns a private, disjoint object graph — nothing is shared, so non-atomic RC is sound. The set of boundary-crossing values is exactly the transferable types (JSON-shaped, acyclic, no `Function`/`Iterator`/cycles — already enforced by the checker), so a deep copy is total and bounded. `Shared<T>` (atomic-RC box + `RwLock`, accessor-only, copy in/out) is the escape hatch for shared *mutable* state; `Frozen<T>` (immortal deep-frozen graph, zero-copy lock-free reads via mutation-inference coercion) for shared *read-only* state. Atomic-RC-everywhere (Option A) and dynamic shared-flag RC (Option D) and COW are rejected (§2.3, §2.3.3) — they tax the non-threaded hot path we just optimised.

2. **Catchable faults via a thread-local async-boundary flag.** A runtime fault (`lin_panic`, array OOB, division by zero, non-exhaustive match, null-spread) historically called `std::process::exit(1)` — uncatchable, correct at the top level (spec §20.1). All such sites now route through `crate::fault::runtime_fault(msg)`: inside an async boundary (thread-local depth > 0) it `panic!`s and unwinds to the boundary's `catch_unwind` (becoming an `Error` at `await`, spec §24.2.2); outside, it keeps the `process::exit(1)` behaviour. The spawned thunk runs inside `fault::with_async_boundary`. `lin_exit` (user `exit()`) is unaffected — intentional termination stays a real exit.

3. **`nounwind` is dropped program-wide when the program uses async.** User-emitted Lin functions are marked `nounwind` (sound: value-based errors, frames never unwind) — but a fault inside a thunk now unwinds *through* Lin frames to the boundary, so `nounwind` is unsound for any function reachable from a thunk. We cannot cheaply prove a given function is unreachable from a thunk, so codegen conservatively drops `nounwind` from all user functions whenever the program references any concurrency intrinsic (detected in `lin-compile` by scanning every module's intrinsic map for the `lin_async`/`lin_parallel`/`lin_worker`/… family, which is reachable only through `std/async`). The overwhelmingly common non-async program keeps `nounwind` and its optimisation value (doc §2.4.3 option a).

**Rationale**: The spec's correctness-by-construction guards (`var`-capture ban, transferable-only returns) were designed anticipating threads — they guarantee a thunk shares only immutable, JSON-shaped, acyclic data with its parent, which is exactly what makes Option C's deep copy total and keeps the single-threaded path atomic-free. Catchable faults are the entire point of `async` being Lin's fault-isolation boundary; routing every fault through one helper that branches on a thread-local keeps the top-level `exit` semantics intact while making thunk faults recoverable. The runtime is `panic = "unwind"` (unchanged), so `catch_unwind` works and unwinding crosses the LLVM/Rust boundary; the only requirement is that the Lin frames in between are not `nounwind`, hence decision 3.

**Consequence**: Programs that use async pay a small code-size/optimisation cost (no `nounwind` on user functions) — measured negligible, and zero for non-async programs. Deep-copying large transferable results at a boundary is the cost of Option C; `Shared<T>`/`Frozen<T>` are the escape hatches so we are never forced into all-atomic RC. `Shared<T>` reintroduces deadlock and RC-cycle hazards (documented); `Frozen<T>`'s immortal graphs are never freed (load-once data only). A genuine (non-fault) panic inside a thunk is also caught and surfaced as an `Error` — acceptable, since a runtime bug in a worker should isolate to that worker rather than abort the process. (Implementation note, post-merge with Rust 1.81+: a panic must not unwind out of a plain `extern "C"` runtime fn — the faulting runtime functions and the thunk-call transmutes are `extern "C-unwind"`, and async-reachable Lin frames get `uwtable` so the unwinder can walk through them.)

## ADR-029: `Shared<T>` — opt-in shared mutable state (runtime box; type enforcement deferred)

**Decision**: `Shared<T>` (ADR-028 §2.3.1) is implemented as a runtime box: an **atomic**-refcounted `SharedBox` wrapping an `RwLock` over the inner value (stored as a boxed `TaggedVal*`). Four built-ins, exported by `std/async`: `shared(v)` (deep-copy-in, atomic rc=1), `get(s)` (read lock, deep-copy a snapshot out), `set(s, v)` (write lock, deep-copy in), `withLock(s, f)` (write lock held across `f`, which mutates the inner value in place; `f`'s result is deep-copied out). The box is boxed as `TaggedVal*(TAG_SHARED)`; its retain/release route to atomic `lin_shared_retain_box`/`lin_shared_release_box`, and the thread-transfer copy path **shares** it by an atomic bump rather than copying through (the nesting rule). The inner object graph keeps ordinary non-atomic RC — it is only reachable while a lock is held, so all access is serialized.

**Rationale**: This delivers the load-bearing guarantee — real, race-free shared *mutable* state without taxing the single-threaded hot path (only the box's refcount is atomic; only `Shared` operations take a lock). Copy-in/copy-out at every boundary means no live reference into the inner graph escapes the lock, so the inner non-atomic RC is sound. Validated under ASan and a multi-threaded `#[test]` (8 threads × concurrent get/set) plus a Lin-level concurrent-`withLock`-push test (no lost updates).

**Consequence**: The compile-time **accessor-only enforcement** (rejecting `push(s, 7)`, indexing, auto-unwrap on a `Shared<T>` as a type error) is **now wired** (follow-up landed): a dedicated `Type::Shared(Box<Type>)` variant is threaded through the checker, IR, and codegen. `shared`/`get`/`set`/`withLock` are typed against it (`shared: <T>(T) => Shared<T>`, `get: <T>(Shared<T>) => T`, `set: <T>(Shared<T>, T) => Null`, `withLock: <T,R>(Shared<T>, (T)=>R) => R`); the stdlib wrappers annotate `Shared` (resolvable by name, like `Iterator`); and compat makes `Shared<T>` **invariant** — compatible only with another `Shared<U>` (inner types recursed) and explicitly NOT widening to `AnyVal`/`TypeVar`, so it can't silently flow into an `AnyVal` parameter and lose the guard. Any non-accessor op on a `Shared` value is therefore a type error (`Argument 1 has type Shared<…>, expected …`). At runtime it is still a boxed `TaggedVal*(TAG_SHARED)` (`is_union_type` / `is_union_ty` include it; RC dispatches through the tag-aware path; `capture_kind` → `CAP_TAGGED` so the transfer copy path shares it by atomic bump — the nesting rule). NOTE: `lin check` does not resolve imports, so this enforcement is visible under `lin build`/`lin run` (which do); a bare `lin check` still sees imported names as `AnyVal`. Remaining caveats unchanged: `withLock` mutates in place, so a scalar accumulator (`n => n + 1`) does not persist (use a one-element array or `get`/`set`); `set` collides by name with `std/array`'s `set` when both are imported (alias one); `Shared<T>` makes reference cycles reachable and Lin has no cycle collector (ADR-024); `withLock` reintroduces deadlock potential (no reentrancy, keep critical sections short).

## ADR-030: `Frozen<T>` — opt-in shared read-only state via deep immortal seal (coercion deferred)

**Decision**: `Frozen<T>` (ADR-028 §2.3.2) is implemented as a deep, transitive **immortal seal**. `frozen(v)` (runtime `lin_freeze`, exported by `std/async`) walks the transferable graph rooted at `v` and saturates every heap node's refcount to `IMMORTAL_RC` (string/array/map/record, recursively). The existing immortal guard on strings is extended to the other heap kinds: `lin_array_release`/`lin_map_release` (and the sealed-record/sum-node releasers) and the corresponding arms of `retain_tagged_payload` (and `lin_rc_retain`, already guarded) become **no-ops** when a node's refcount is `>= IMMORTAL_RC`. The thread-transfer copy path shares an immortal array/object by reference (zero-copy), never deep-copies through it. `frozen(v)` returns `v` (now frozen) — the value keeps its plain type, so readers use it transparently.

**Rationale**: The trap with shared read-only data is that a read-only function compiled once against `T` does **non-atomic** `retain`/`release` on its parameter; run on N threads sharing one value, those refcount writes race even though the contents are never written. Making the graph immortal turns retain/release into guarded no-ops that only *read* the sentinel — and a race needs a writer, so concurrent reads of the count are race-free. Therefore the read-only function's existing non-atomic RC runs correctly on a shared frozen value **with no recompilation, no lock, and no atomics**. This is the interned-string immortality trick (already shipped) generalized from one string to a whole graph. Validated by a multi-threaded test (a frozen array read concurrently by N threads) under ASan.

**Consequence**: **Immortal ⇒ never freed.** `frozen` is for load-once, program-lifetime reference data (one O(size) seal at startup); a `frozen()` value created-and-discarded in a loop **leaks** — documented in STDLIB.md. The **mutation-inference read-only coercion** (the §2.3.2 rule that lets a `Frozen<T>` be passed to a `T` parameter *iff the callee doesn't mutate it*, rejecting mutating callees at compile time) is **deferred** — it needs a dedicated `Type::Frozen` variant plus an interprocedural per-parameter mutation-inference pass cached in `ModuleSignature`. Today `frozen(v): T` returns the plain type, so reads "just work", but *mutating* a frozen value is not a compile error — the mutation is silently a no-op on the immortal node (and lost) rather than diagnosed. The runtime immortality/zero-copy-share semantics are fully enforced and safe. A frozen graph is acyclic and immutable, so unlike `Shared<T>` it adds no deadlock and no new cycle hazard.

## ADR-031: Two unary operators — bitwise `~` and logical `!`; unary minus is sugar for `0 - x`

**Decision**: Lin has exactly **two** prefix unary *operators*: bitwise complement `~` (§27.2) and logical not `!` (§8.1). There is **no unary-minus operator** — but a leading `-` on a non-literal is parse-time **sugar for subtraction from zero**: `parse_primary` desugars `-expr` into the binary `0 - expr` (`Expr::BinaryOp { left: IntLit(0), op: Sub, right: expr }`, `lin-parse/src/parser/expr.rs`), so there is no `UnaryOp::Neg` in the AST and no negation typing rule — `-x` *is* `0 - x` and obeys ordinary numeric typing. (A leading `-` directly before digits is instead absorbed into a numeric literal by the lexer, §2.7.) This desugaring predates the `!` work and is relied upon by checked-in code (e.g. `examples/matrix/matrix.lin`'s `-s`). Both genuine unary operators are right-associative and bind tighter than `*` but looser than postfix call/index/dot (§8.2), so `!!x` parses as `!(!x)` and `!a == b` parses as `(!a) == b`. Negated *patterns* (e.g. `is !true`) are explicitly out of scope.

**Rationale**: This supersedes the original v1 design of `~` as the *single* sanctioned unary operator. `!` was added because boolean negation otherwise had to be spelled `x == false` — pervasive boilerplate in stdlib (`std/array`) and user code. It reuses the existing unary pipeline end-to-end: the lexer emits a new `Bang` token, the AST gains `UnaryOp::Not`, IR lowering maps it to the same `crate::ir::UnaryOp::Not` as `~`, and for an `i1` a bitwise-not *is* a logical-not, so codegen's existing `build_not` arm needs no change. When the operand is not statically `Bool` (e.g. a boxed `TypeVar` through a generic lambda), lowering routes it through `lower_cond_as_bool` first to unbox/coerce to a raw `i1`.

**Consequence**: Typing rules differ by operator — `~x` requires an integer and yields that integer type; `!x` requires `Bool` and yields `Bool`; a float operand to `~` (or a non-`Bool` to `!`) is a compile-time error. This supersedes the spec's older "the only unary operator is `~`" / "no unary operators in v1" statements (§2.7, §8.1, §27.2, decision-list #9), now updated to "exactly two unary operators (`~`, `!`); leading `-` is a numeric literal or sugar for `0 - x`". An earlier revision of this ADR (and the matching spec text) overstated the rule as a flat "no unary minus", which read as though `-x` on a computed value was rejected; in fact it has always parsed as `0 - x`, so the wording now distinguishes "no unary-minus *operator*" from "`-x` is sugar".

**Absorbs a duplicate two-unary-operator record**, which restated the same rule and spec-text updates; both are now this one.

## ADR-032: `AnyVal` is a covariant sink — closing the AnyVal→concrete cast hole

**Decision**: `AnyVal` (modelled as `Type::TypeVar(u32::MAX)`, see `types.rs::is_json`) is made a **covariant sink**: anything is assignable *into* `AnyVal` (concrete `T → AnyVal` stays allowed, so `writeJson(value: AnyVal)` and the pervasive "store anything as AnyVal" patterns keep working), but an `AnyVal` *value* is **not** assignable *out* to a fully-concrete **structured object** target — one that (after unfolding `Named` types) is an `Object` with at least one required, non-nullable field. So `val p: Person = readJson(...)` (where `Person = {name: String, age: Int32}`) is now a type error; the value must be decoded via `fromJson` (ADR-033) or narrowed via `is`/`has`. The fix splits the old blanket `(_, TypeVar(_)) | (TypeVar(_), _) => true` arm in `compat.rs` into: (1) `(_, TypeVar(MAX)) => true` (sink), (2) `(TypeVar(MAX), target) => lenient_json || !requires_structured_decode(target)`, (3) the existing permissive arm for all *other* (non-MAX) TypeVars — genuine inference vars, the `9000+` generic slots, intrinsic vars — so inference is unchanged. `requires_structured_decode` deliberately treats only required-field objects as the hazard: `AnyVal` flowing into scalars (`Int32`/`Int64`), buffers (`UInt8[]`), opaque handles, open objects (`{}`), arrays, functions, iterators, or anything still containing a TypeVar stays permissive — those are the language's handle/buffer/polymorphic-return patterns, which have no `fromJson` remedy and predate this change.

**Rationale**: The old rule made `AnyVal` bidirectionally compatible with *everything*, so a value read from an `AnyVal` source could be silently bound to a richly-typed annotation with **zero validation** — the annotation was a lie. Drawing the line at required-field objects catches the real "I claimed this JSON is a `Person`" hazard (the one a decoder can fix) while not breaking the thousands of existing scalar/handle/buffer flows. The leniency is scoped: a per-`Checker` `lenient_json` flag is set **only** for the trusted embedded stdlib (whose wrappers forward `AnyVal` handles into concrete intrinsic/foreign params by design, e.g. `lin_parse_json`, `pathMatch`); user modules and user-defined imported modules always check strictly. After this change the only sound `AnyVal → T` conversions are (a) `fromJson` (validated decode) and (b) `is`/`has` narrowing (a separate `checker/pattern.rs` path that branches on `ty.is_json()` directly and is backed by runtime tag checks, so it stays sound and is unaffected).

**Consequence**: The predicted blast-radius migration sites (`pathMatch`'s `String` params, `lin_parse_json`'s `String` param) did **not** in fact break: their targets are scalars, not required-field objects, so the narrower `requires_structured_decode` rule leaves them permissive — no stdlib widening was needed. The whole stdlib, example suite, and test suite compile unchanged. The scalar/handle escape hatch is a deliberate soundness gap (`AnyVal → Int32` is still unchecked) accepted to avoid a disruptive migration; tightening it later (e.g. a `fromJson` for scalars) is additive. `lin build` of `val p: Person = readJson(...)` (and the direct `val p: Person = jsonReturningCall()` form) now surfaces `Expected type {...}, got ?T4294967295`; the remedy is `Person.fromJson(...)`. (Note: `lin check` of a *single* file leaves imported functions' return types as fresh inference vars rather than `AnyVal`, so the gate cannot fire there for an imported call — the full `lin build` pipeline, which resolves import signatures, is the authority. A bug where a zero-param or all-`AnyVal`-param `AnyVal`-returning function was misclassified as the opaque `Function` annotation — and its `AnyVal` return freshened into a permissive inference var, slipping the gate — was fixed in `infer_call` by requiring the opaque shortcut to have a *non-empty* all-`TypeVar(MAX)` param list.)

**Scope decision — total vs structured (empirically locked)**: a *total* gate (rejecting ANY `AnyVal → concrete T`, including scalars and arrays) was implemented and run against the full suite. It broke (a) the stdlib's pervasive **polymorphic-return idiom** — `slice`/`concat`/`accept`/`wait`/etc. return `AnyVal` and are routinely assigned to concrete `val`s (`val sub: UInt8[] = slice(bytes, 1, 4)`, `val code: Int64 = wait(pid)`, socket `accept(): Int32`) — and (b) **`is`-narrowing into a concrete branch** (`if j is String then j else ""`, whose narrowed value is still statically `AnyVal`). Empirically: `test_is_narrowing_still_works`, `test_slice_preserves_element_type`, `test_net_tcp_loopback_echo`, `test_net_udp_loopback_roundtrip`, `test_proc_spawn_read_wait`, `test_proc_wait_exit_code` all failed under the total gate. These patterns have **no `fromJson` remedy** and forcing one is hostile, so the total scope was rejected and the gate is **scoped to required-field structured objects** — the genuine "unchecked object decode" hazard. This matches the structured-object-only conclusion anticipated in the plan.

## ADR-033: `fromJson` — type-directed JSON decode (descriptor-driven runtime interpreter)

**Decision**: `T.fromJson(json)` (and the equivalent `fromJson(T, json)`) is a **checker special form** that validates an `AnyVal` value against the target type `T` and yields `T | Error`. It is recognised by the surface name `fromJson` at the call site (intercepted in both `infer_call` and `infer_dot_call` *before* arg0/receiver is inferred as a value, since arg0 is a *type*, not a runtime value — so unlike `print`/`for` no `lin_*` wrapper can express it). `std/json` exports a `fromJson` stub purely so the import resolves and `lin check` sees the name; the stub body is never used for real call sites. Validation is implemented as a single generic runtime interpreter `lin_from_json(value, descriptor)` driven by a compact, position-relative byte **descriptor** emitted per call site by codegen (`DescEncoder`), so emitted code is O(1) per site and recursion/cycles are finite back-edges (memoised by named type). The interpreter walks value+descriptor in lockstep, returns the input **cloned** (`lin_tagged_clone`, +1 independently owned) on success or a fresh `Error` on the first structural mismatch, building a JSONPath-ish `path` (e.g. `$.address.city`) during the walk. `Error` is a structural object alias `{ "type": "error", "message": String }` (resolved by `resolve_named_cycle`, not a new `Type` variant — cf. ADR-029), and the runtime error value also carries a `"path"` field, which width subtyping permits.

This ADR records three load-bearing semantic choices and their trade-offs:

- **(a) Union variant selection is FIRST-MATCH-WINS.** A `KIND_UNION` node tries each variant in declaration order and accepts the first that validates. **Trade-off**: for overlapping, non-discriminated object variants the most-permissive / first-listed variant *shadows* more-specific ones — e.g. with `{ "k": String } | { "k": String, "w": Int32 }`, an input that has both `k` and `w` matches the first variant. The *runtime data is fully preserved* (the same value is returned, no fields are dropped), but the *static type* the program reasons about is the matched variant, which may be the wider one. **Recommendation**: give union variants a discriminant field (e.g. a literal `"type"` tag) so exactly one variant matches; list more-specific variants first when overlap is unavoidable. First-match-wins was chosen for v1 because it is predictable, order-explicit, and matches the spec's first-error policy spirit; a "best/most-specific match" rule would be ambiguous and costly.

- **(b) Number policy is target-type-driven.** An **integer** target requires the JSON number to be integral and within the target's width/signedness range (a float like `3.14` is rejected; an integral float like `5000000000.0` against `Int32` is rejected as out of range). A **float** target (`Float32`/`Float64`) accepts any JSON number. An **unconstrained** target (`AnyVal`/a `TypeVar`, encoded as `KIND_JSON`) accepts any number as-is with no narrowing — number-range validation is intentionally skipped there by design. (Note: a bare suffixless integer *literal* in Lin source is typed `Int32` and truncated by the lexer per spec §21 *before* it can reach `fromJson`, so genuine out-of-range integers arriving from real JSON parsing are the cases the range check guards.)

- **(c) `Error` is a structural object alias, but `is Error` IS made to discriminate.** `Error` is `{ "type": "error", "message": String }` (the tag was `String` until ADR-144 made it the literal `"error"`) (open, resolved by `resolve_named_cycle`; the runtime value also carries `"path"`). A *bare* tag check would match any object, so to make the agreed idiom `match result | is Error => .. | is Person => ..` work, **`is Error` is desugared in the checker (`check_pattern`, `Pattern::TypeName == "Error"`) into the value-constrained object pattern `{ "type": "error", "message": _ }`.** This reuses the existing object-pattern lowering (`lower_object_pattern_test`) which checks field presence AND `scrut["type"] == "error"` at runtime — exactly what distinguishes a decode failure (always `"type": "error"`) from a decoded value (any other shape). Standalone `Expr::Is` was routed through the same object-pattern path (its old `IsType` lowering mapped an object pattern to `Type::Never`/tag `0xFF`, which never matched). Exhaustiveness was taught to count this desugared pattern as covering the `Error` union variant. Chosen over adding a dedicated `Type::StrLit` literal-type (which would touch ~20 exhaustive `Type` matches across codegen/boxing/representation — too invasive, cf. ADR-029) and over a new `Type` variant. **Former residual trade-off, now RESOLVED by ADR-036:** when this ADR was written, the standalone expression form `result is Person` compiled to a bare `TAG_OBJECT` check, so it *also* matched the Error object and the `is Error` arm had to come first or a decode failure would route into the `Person` arm and fault on `result["name"]`. ADR-036 makes `is <ObjectType>` check the target's required fields (and types) in **both** the match-arm and expression paths, so `is Person` no longer matches an Error object and the arm order is no longer load-bearing. The `result["type"] == "error"` discriminant still works and remains valid for code that prefers it.

**Rationale**: A descriptor + one generic interpreter (validator strategy C) beats inlining per-site LLVM (code bloat, recursion needs emitted helpers) and per-type generated functions (still heavy IR, forward-decl cycle handling): it keeps generated code tiny, reuses the existing tag/unbox runtime primitives, makes recursion trivial (table indices), and makes the walker ordinary, unit-testable Rust. Returning a **clone** rather than the same retained pointer (a deviation from the original plan note) keeps ownership symmetric: the `fromJson` result is registered `+1 owned` in lin-ir, and the input value temp is independently owned and released by normal liveness — returning the *same* pointer would alias two owners and double-free. Verified under AddressSanitizer: no use-after-free / double-free; the decode-`Error` builder (`make_decode_error`) releases its locally-created key/value strings after `lin_object_set` retains them, so error values are leak-clean (only the program-lifetime interned string-literal cache leaks, as elsewhere).

**Consequence**: The input `AnyVal` is **borrowed** (never consumed); the result is unconditionally a fresh `+1`-owned value (clone on success, fresh `Error` on failure); the descriptor is a static const global (never freed). The target is a type name (an alias or built-in) or an inline array type (`Int32[].fromJson(...)`, `(A | B)[].fromJson(...)`, ADR-130); only fixed-array, object, generic and bare union targets need a `type` alias. A user who shadows `fromJson` with a *local* binding defers to the normal call path; a global user `fromJson` called with a real type-name arg0 would still be intercepted (an accepted, low-risk corner). `Iterator`/`Function`/`Never`/`TypeVar` target fields encode as `KIND_JSON` (accept-any), since they are not JSON-shaped and have no meaningful structural check.

**Absorbs the discriminant-literal decode fix.** A `Type::StrLit(s)` target field encodes as a dedicated descriptor node `KIND_STRLIT = 10` carrying `{ u16 lit_len, lit_bytes }`, and the runtime interpreter (`lin_from_json`, `lin-runtime/src/decode.rs`) validates the JSON value is a string **and** equals that exact literal (e.g. `expected "alpha" at $.kind, got "beta"`). This replaces the original v1 `KIND_STRING` placeholder, which accepted any string in a discriminant slot and let first-match-wins (a) silently mis-decode a wrong-tagged union (e.g. `Result.fromJson({ "type": "bogus", … })` succeeded). With `KIND_STRLIT`, each union variant's discriminant literal is checked during the probe, so `{ "type": "failure", … }` fails the `"success"` variant and correctly falls through. A plain `Type::Str` field still encodes as `KIND_STRING` (any string), so ordinary string decoding is unchanged; encoder (`codegen/intrinsics.rs`) and decoder are kept in sync.

## ADR-034: Singleton string-literal types

**Decision**: A string literal in **type** position is a singleton type. `Type::StrLit(String)` is a
new `Type` variant (mirrored by `TypeExpr::StringLit` in the surface AST and parsed in
`parser/types.rs` before the `_` fallback). It admits only the one string value. This makes the
spec §19 tagged union discriminate at compile time:

```txt
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val r:   Result<Int32, String> = { "type": "success", "value": 1 }   // OK
val bad: Result<Int32, String> = { "type": "nope",    "value": 1 }   // compile error
```

The guiding principle is **"`StrLit` is `Str` at runtime, a singleton at check-time."** A
`StrLit("x")` value is represented at runtime *identically* to a `String` — same `TAG_STR`/6 tag,
same `string_ptr_type` llvm type, same boxing/unboxing, same refcounting, same `toString`. So
nearly every exhaustive `Type` match in `lin-ir`/`lin-codegen` simply grew a new arm grouped with
`Type::Str` (`Type::Str | Type::StrLit(_)`), and a `StrLit` lowers to an owned `Str` temp. The only
genuinely new logic is at check-time.

**This REVERSES the avoidance of a new `Type` variant that ADR-029/049 chose.** ADR-033 explicitly
rejected "adding a dedicated `Type::StrLit` literal-type (which would touch ~20 exhaustive `Type`
matches across codegen/boxing/representation — too invasive)". That cost was paid here, but the
"`StrLit` = `Str` at runtime" mitigation made it mechanical: each of those ~20 sites does *exactly*
what the `Str` arm does, so there is no new representation, no new runtime primitive, and no new RC
class. The three RC classifiers that must stay in lockstep — `lin-ir::lower::is_rc_type`,
`lin-ir::rc_elide::is_rc_type`, and `lin-codegen::types::ty_is_concrete_rc` — all treat `StrLit`
as a refcounted string, and release routes through `string_release` (retain uses the tag-aware
`lin_rc_retain`, identical to `Str`). Validated under AddressSanitizer: a `String`-typed and a
`StrLit`-typed loop (1000 iterations each, build-and-discard) produce an *identical* leak profile
(4140 bytes / 3 allocations — the program-lifetime interned literal cache, leaked by design as
elsewhere), with **no** use-after-free, double-free, or refcount underflow. The §19 divide/Result
example runs and discriminates both branches cleanly under ASan too.

**Compat rules (`compat.rs`, after the `Shared`/`TypeVar(MAX)` arms, before numeric/union/object)**:
1. `(StrLit a, StrLit b) => a == b` — two singletons compatible iff equal.
2. `(StrLit, Str) => true` — a literal widens to the open `String` type.
3. `(Str, StrLit) => false` — load-bearing rejection: an arbitrary string is not statically known
   to equal the singleton, so `val t: Tag = someString` is an error.
4. The `AnyVal`-sink arms are unchanged; an object with a (non-null) `StrLit` field is already treated
   as "structured" by `requires_structured_decode`, so an `AnyVal` value still cannot be silently
   bound to a literal-discriminated object — it must go through `fromJson` or `is`/`has` narrowing.

**Bidirectional refinement (`checker/expr.rs`)**: a bare string-literal *value* still infers to
`String` (`infer_expr` is unchanged — §25). Narrowing happens only in `check_expr` against an
expected type: (a) `Expr::StringLit` against an expected `StrLit("t")` is accepted iff equal and
yields a `StrLit("t")`-typed node (`TypedExpr::StringLit` gained a `Type` field, normally `Str`);
(b) `Expr::Object` against an expected object/union/named type pushes the expected field types down
per-field, and for a union *selects the variant by matching the discriminant literal*, erroring with
the list of valid tags if none match. To make this reach the §19 `divide` body — an
`if/then/else` returning object literals — the expected return type is now pushed into the function
body (and through `if`/block tail positions), but **only when the declared return type mentions a
`StrLit`**, so all other inference and error messages (e.g. "Function body has type …") are
unchanged. This mirrors the existing array-literal refinement pattern.

**`fromJson` validates the exact literal value (ADR-033).** A `StrLit` field encodes as a
`KIND_STRLIT` descriptor node carrying the expected bytes; the runtime interpreter (`lin_from_json`)
checks the JSON value is a string AND equals the singleton, reporting e.g.
`expected "alpha" at $.kind, got "beta"`. This makes `Result.fromJson(...)` reject a wrong
discriminant tag, so the union's first-match-wins probe discriminates variants by their literal tag
(a `{ "type": "failure", ... }` value fails the `"success"` variant's `KIND_STRLIT` check and falls
through to the `"failure"` variant). Superseded the original v1 `KIND_STRING` placeholder.

**Limitations / scope (deliberate, v1)**:
- **`AnyVal → StrLit` stays permissive (unchecked) in user code.** A `AnyVal` value IS assignable to a
  `StrLit` target (`requires_structured_decode(StrLit)` is false — a literal is scalar-like), exactly
  as `AnyVal → Int32` is unchecked (ADR-032 scalar gap). `fromJson` is the validated path. Tightening
  this would diverge from the scalar-gap policy, so it is left consistent by design.
- **Exhaustiveness (Step F) was NOT implemented.** Recognising a literal-discriminated `has`/`is`
  arm as covering a specific union variant is *not* done. This is safe: the existing exhaustiveness
  checker already requires an `else` (or a covering arm) for *any* object-union `has`-match — literal
  or not — and emits a diagnostic when absent; that behaviour is unchanged and consistent. Adding
  partial literal-coverage recognition risked inconsistency for marginal benefit, so it was skipped
  (the §19 examples use `else`, which always satisfies exhaustiveness).
- **Numeric and boolean literal types are out of scope** — only string literals are singletons.

**Consequence**: `lin build`/`lin run` of a wrong-tag object now reports e.g. *"Object does not
match any variant of …; expected a discriminant tag in [\"failure\", \"success\"]"* at the object's
span; a `String → literal` assignment reports *"Expected type \"ok\", got String"*. Literal tags
survive generic substitution (`Result<Int32, String>` and `Result<String, Int32>` both
discriminate), since `substitute` passes `StrLit` through its `_ => ty.clone()` tail. As with
`lin-check` generally, a single-file `lin check` leaves an imported function's return type as a
fresh inference var, so the strictest checking is via the full `lin build` pipeline. Verified: full
suite green (288 integration + 6 + 33 + 7; stdlib 19 files; examples 22 files), plus the new
`examples/result/main.lin` fixture.

## ADR-035: Imported types usable in type position

**Decision**: An `export type Foo = ...` declaration can be imported (`import { Foo } from "m"`,
including `Foo as Bar` aliases) and used in a type annotation in the importing module. Spec §22.3
always promised this ("Types may be imported with the same syntax"), but it was never implemented:
type exports were dropped at the module boundary, so a use-site hit *"Unknown type 'Foo'"*.

**Why it was missing**: a `type` decl produces no runtime code, so the checker resolved it into its
local `TypeEnv::type_decls` and then returned `TypedStmt::Expr(NullLit)` — it left no trace in the
`TypedModule`. `ModuleSignature::from_module` only scanned `TypedStmt::Val`, so the dependent
module's checker (which is seeded from the signature via the `import_types` map) never learned the
name. Value imports worked; type imports silently didn't.

**Mechanism**: mirror the value path one level up, as *module metadata* rather than a statement.
- `TypedModule` gains `exported_types: HashMap<String, (Vec<String>, Type)>` (params + resolved
  body), populated in `check_module` from each `export type` via `env.lookup_type` — alongside the
  existing `intrinsics` metadata map. It is **not** a `TypedStmt`, so `lin-ir` lowering, codegen,
  liveness, and rc_elide are entirely unaffected (they never see it).
- `ModuleSignature` gains `type_exports` (copied from `exported_types`), so dependents that only
  load the `.sig` still get types. Both new fields are `#[serde(default)]`, so stale `.typed`/`.sig`
  caches deserialize as empty and trigger a graceful re-check rather than an error.
- `Checker` gains an `import_type_decls: (module, name) -> (params, body)` input (the type-level
  analogue of `import_types`). `lin-compile` populates it from each import's `type_exports`.
- A new `register_imported_types` pre-pass (run before `forward_declare_types`, since
  forward-declared signatures may annotate with imported types) walks the `Import` stmts and, for
  each binding matching `import_type_decls`, calls `env.define_type(local_name, params, body)`
  honouring `as` aliases.

The body stored is the **fully resolved** type (Named cycle points preserved), so no cross-module
type-env lookup is needed at the use site — it resolves like a local `type` alias. Generic exported
types work because the stored `params` flow through the same `substitute` path as local generics.

**Scope/limits**: registration is scoped to what is imported — referencing `Foo` without importing
it is still *"Unknown type"* (verified by `test_imported_type_unknown_without_import`). Verified:
the web-server example now does `import { HttpRequest as Request, HttpResponse as Response } from
"std/http"` (its local `Request`/`Response` aliases deleted); full suite green; imported types
round-trip through both cold and warm module caches.

## ADR-036: `is <ObjectType>` deep type validation

**Decision**: `x is <Name>` (where `Name` resolves to a non-empty object type, e.g.
`Person = { "name": String, "age": Int32 }`) validates field **types recursively** at runtime, not
merely that the fields are present. The match succeeds only when `x` genuinely conforms to
the target type — so the binding narrowing the matched arm performs is **sound**. The deep walk is
the *same* operation as `fromJson`'s structural validator (ADR-033): it is **reused, not
duplicated**. A new runtime entry point `lin_matches_schema(value, descriptor) -> u8` runs the
existing `validate` walker (`lin-runtime/src/decode.rs`) and returns a bool (`{ let d = Desc { base:
desc }; let mut p = String::new(); validate(value, &d, 0, &mut p).is_ok() as u8 }`); the mismatch
error string is discarded on the cold path. This inherits fromJson's number policy verbatim
(`KIND_INT` integral + width/sign range, `KIND_FLOAT` any number, `KIND_STRLIT` exact value,
`KIND_OBJECT` recursive, `KIND_ARRAY`/`KIND_FIXED`/`KIND_UNION` as in ADR-033) — exactly the
consistent, sound semantics wanted.

**Wiring** (mirrors `Intrinsic::FromJson { target, named_defs }`):
- **Checker** (`checker/pattern.rs`): `check_pattern` for `Pattern::TypeName` whose resolved type is
  a non-empty `Type::Object` now produces a **new typed-pattern variant**
  `TypedPattern::TypeCheckDeep(Type, Vec<(String, Type)>, Span)` carrying the object type plus the
  resolved bodies of every reachable `Named` type (via the existing `collect_named_defs` helper,
  promoted to `pub(crate)`) so IR lowering — which has no type environment — can build the
  (possibly recursive) schema descriptor. Plain primitives, unions, and non-object named types keep
  the bare `TypeCheck` (and its `IsType` tag check); `is Error` keeps its value-constrained object
  pattern (`error_discriminant_pattern`); empty object types `{}` keep `TypeCheck` (bare tag check).
- **A new variant, not a field on `TypeCheck`, was chosen.** `TypeCheck(Type, Span)` is matched in
  ~8 places; adding a field touches all of them invasively. The variant localizes the change: the
  sites that needed updating just treat `TypeCheckDeep` like `TypeCheck` — narrowing
  (`checker/pattern.rs`, narrow to the carried `Type`), zonking (`zonk.rs`, zonk the `Type` and the
  `named_defs` bodies), exhaustiveness (`exhaustiveness.rs`, count it as covering its variant),
  and the IR pattern helpers `pattern_type_check` / `pattern_elem_type` / the no-binding arm in
  `lower.rs`. Only the two `is <ObjectType>` emit sites diverge.
- **IR** (`lin-ir/src/ir.rs`, `lower.rs`, `liveness.rs`): a new instruction `MatchesSchema { dst,
  val, target, named_defs }` (payload mirrors `FromJson`). The two former `is <ObjectType>` sites —
  the standalone `TypedExpr::Is` arm and `lower_match_pattern`'s
  `Is(TypeCheckDeep(..))` — now emit `MatchesSchema` instead of `HasPattern`. `val` is the
  already-boxed-to-AnyVal scrutinee, exactly as the `HasPattern` path boxed it (`box_to_json`);
  liveness treats it as `(uses val, defs dst)`.
- **Codegen** (`codegen/match.rs`, `mod.rs`): `MatchesSchema` reuses `emit_from_json_descriptor`
  (promoted to `pub(crate)`) to emit the same static descriptor global the `FromJson` path builds,
  then calls `lin_matches_schema(val, desc)` and truncates the returned `i8` to a bool. Branchless,
  single basic block — composes inside match-arm test blocks like `compile_ir_has_pattern`.

**RC/memory**: `lin_matches_schema` **borrows** `value` (no clone, no release) and reads a static
const descriptor — no ownership change, low risk. The input value temp's ownership is unchanged from
the `HasPattern` path; the `box_to_json` boxing is still done before `MatchesSchema`.

**Unchanged behavior** (verified): `has { .. }` and inline `is { .. }` object patterns stay
presence + value-constraint (`lower_object_pattern_test`); `is Error` stays the value-constrained
object pattern and still discriminates a decode failure from a decoded value in either arm order;
empty object types `{}` keep the bare tag check; all `fromJson`, async/await `Error`, and
literal-type/union tests stay green.

**Consequence**: `is <ObjectType>` narrowing is now sound — the runtime enforces what the type
narrowing claims. Recursive types (`type Tree = { "value": Int32, "children": Tree[] }`) terminate
because `collect_named_defs` is bounded by a `seen` set and the descriptor encoder memoises Named
nodes as finite back-edges. Number policy is consistent with `fromJson`: `is { "n": Int32 }` rejects
`3.14` (non-integral) and accepts `5.0` (integral). Verified end-to-end via `lin build`: deep
rejection of a wrong (incl. nested) field type, a valid value matching with sound narrowed field
access (`v["age"] + 1` = correct number), `is Error` still discriminating, and recursive `Tree`
validation. Full suite green (302 integration + 6 + 33 + 29 + 7; 42 stdlib/examples test files).

**Absorbs an earlier presence-only check.** An earlier record first made `is <ObjectType>` check required-field
**presence** (closing the unsoundness where `is Person` matched *any* object — including a `fromJson`
decode error or `{ "foo": "bar" }` — and then narrowed the binding to `Person`, so a subsequent
`x["name"]` could null-deref). It was explicitly presence-only: `is Person` on `{ "name": 1, "age":
"x" }` (keys present, wrong types) still matched, deferring field-*type* validation. This ADR closes
that residual gap — a present-but-wrong-typed field now fails too (so `x["age"] + 1` never operates
on a string), while a missing field still fails via the `KIND_OBJECT` walk. Both the match-arm and
standalone-expression forms go through `MatchesSchema`; width subtyping (extra fields) is preserved.

## ADR-037: `std/proc` consolidated into `std/process` (batch + streaming)

**Decision**: There were two documented subprocess modules — a working low-level `std/proc`
(`spawn(argv)` → `Int64`, `readStdout`, `wait` → exit code) and an unimplemented high-level
`std/process` (`exec`/`shell`/`cwd`/`chdir`, `spawn(command,args)`, `wait` → `ExecResult`). They
are merged into a single `std/process` exposing **both** styles:
- **Batch**: `exec(command, args)` / `shell(command)` run to completion and return an
  `ExecResult { status, stdout, stderr }`; `cwd()` / `chdir(path)`.
- **Streaming**: `spawn(command, args)` → opaque `ProcessHandle` (`Int64`); `readStdout(handle, buf)`
  reads the piped stdout incrementally; `kill`; `wait` → exit code (`Int32`).

**Why both, and why `wait` stays exit-code**: streaming and batch don't compose on one handle —
`readStdout` drains the pipe, so a `wait` that returned full stdout (as the doc'd `std/process.wait`
implied) would come back empty. Rather than maintain two registries or silently break streaming, the
batch path (`exec`/`shell`) owns "collect all output", and the streaming `wait` returns just the exit
code. `spawn`/`exec` both take `(command, args)` (the doc'd `std/process` shape); the old argv-array
`spawn(["sh", ...])` form is gone.

**Mechanism**: runtime `crates/lin-runtime/src/proc.rs` → `process.rs`, intrinsics renamed
`lin_proc_*` → `lin_process_*`, adding `lin_process_{exec,shell,cwd,chdir}` (the batch fns build an
`ExecResult` object / run `Command::output()`). Streaming fns keep the monotonic-id `Child` registry
unchanged. `stdlib/proc.lin` → `process.lin`, embedded as `"std/process"` in `lin-compile`. The
stdlib wrappers dogfood ADR-035 (imported types): `ExecResult` is an exported record type and
`ProcessHandle` an exported `Int64` alias, used in the wrapper signatures.

**RC/memory**: `make_exec_result` follows the leak-clean object-build pattern (`fs::make_decode_error`)
— `lin_object_set` retains the key and the value's inner string, so the local `+1` from each
`make_string` is released afterward; the object becomes sole owner and freeing the returned box frees
everything. (The older `make_response_object`/`make_error_obj` skip this; they are program-lifetime
singletons so it never mattered, but `exec` is called repeatedly.) Verified leak-free under
LeakSanitizer (the only residual reports are pre-existing program-lifetime interned string literals).

**Migration**: the lone consumer (`examples/processes`) and the proc tests were updated to the new
`spawn(command, args)` form and `std/process` import. Verified: stdlib + example suites green; three
integration tests (`test_process_spawn_read_wait`, `test_process_wait_exit_code`,
`test_process_exec_and_shell_batch`) pass.

## ADR-038: OS resources are opaque integer fd handles

**Decision**: Operating-system resources exposed by `std/net`, `std/process`, and `std/time`
(timers) are represented to Lin code as **opaque integer handles**, never as runtime object values. A
socket fd is an `Int32` (`udpBind`/`tcpListen`/`tcpAccept`/`tcpConnect` return `Int32 | Error`); a
subprocess handle is an `Int64` (`std/process.spawn` returns a `ProcessHandle`, an exported `Int64`
alias — ADR-037). The integer is meaningful only to the runtime, which keeps the real `fd`/`Child` in
a side table keyed by the integer; user code passes it back to the relevant intrinsic
(`udpRecv(fd, …)`, `wait(handle)`, …). See spec §27.4–§27.6.

**Rationale**: This upholds the §25.1 "no hidden open-handle values" convention already used for
stdin/stdout/filesystem — there is no `Socket` or `Process` object kind to add to the runtime, no new
boxing, and no lifetime/RC story for OS handles. An integer is transferable, comparable, and trivially
representable. Fallible operations return the `T | Error` shape (§25.1); a non-blocking read with no
data yet returns `Null` (not `Error`), so poll loops read naturally (`recv`/`accept` →
`Int32 | Null | Error`).

**Consequence**: No new runtime *kind* is introduced for sockets/processes — they reuse the existing
integer representation (a typed alias like `ProcessHandle` is just `Int64` for readability, not a
distinct kind). The cost is that handles are not type-distinct from ordinary integers; misuse (passing
the wrong integer) is not caught by the type system, consistent with the deliberately-unsafe nature of
the low-level layer. The `Int32`/`Int64` split is pragmatic: fds fit in 32 bits, process handles use 64
to match the platform child representation.

## ADR-039: Share-nothing concurrency — no Mutex/atomics primitive — *superseded*

> **Superseded by ADR-028/029/030 (2026 rationalisation).** This recorded a
> strict "no shared-memory primitives; cross-thread mutable state only via a
> `Worker`" stance. That absence was reversed: `Shared<T>` (ADR-029) is exactly an
> opt-in cross-thread shared **mutable** cell (atomic-refcounted `RwLock` box) and
> `Frozen` (ADR-030) is opt-in shared **read-only** state. Share-nothing remains
> the *default* (copy-by-default transfer, ADR-028); the `Shared`/`Frozen` boxes
> are the deliberate, narrow opt-in escapes, and a `Worker` is still the right tool
> when the state has behaviour or a lifecycle (`SPECIFICATION.md` §24.7).

## ADR-040: Flat unboxed arrays for scalar element types

**Decision**: An array whose element type is a fixed-width scalar — `Int8`/`Int16`/`Int32`/`Int64`,
`UInt8`/`UInt16`/`UInt32`/`UInt64`, `Float32`/`Float64` — is stored as a **packed, unboxed,
contiguous buffer** (one element-width slot per element, no per-element tag), not as an array of boxed
`TaggedVal`s. The runtime provides a flat variant per family
(`lin_flat_array_alloc_{i8,i16,i32,i64,u8,u16,u32,u64,f32,f64}` and matching push/index). A `UInt8[]`
is therefore a literal byte buffer (spec §27.1). Semantically these remain ordinary `T[]` arrays —
every array operation (literals, indexing, in-place write, `length`, `push`, `slice`, `concat`, `==`,
the `std/array` combinators) works identically; the representation is an implementation detail.

**Rationale**: Byte/scalar buffers are the substrate for binary protocols, `std/bytes`, and socket
I/O (`recv` fills a caller-owned `UInt8[]`). Boxing each byte as a tagged value would cost ~16× the
memory and defeat the point. Because the element type is statically known, codegen selects the flat
representation with no runtime tag dispatch. Mixed/`AnyVal`/object arrays keep the boxed tagged
representation; only statically-scalar element types go flat.

**Consequence**: Codegen and the runtime must convert between flat and tagged forms at boundaries where
a flat array meets an `AnyVal`/dynamic context (`lin_flat_to_tagged_*`, used e.g. by `toString` and
dynamic length). The flat/boxed distinction is why `concat`/`slice` are flat-representation-aware:
slicing/concatenating a `UInt8[]` yields a `UInt8[]` whose elements read correctly, not a boxed array
of zeros. `is_flat_scalar` (codegen) is the single predicate deciding the representation and must stay
consistent with the runtime's family set.

## ADR-041: Closures OWN their captures (retain on capture, release on free)

**Decision**: A closure's environment now OWNS one reference per heap/union capture — the same ownership rule arrays and objects already follow for stored elements. At `MakeClosure` the lowerer takes ownership of each capturing value (concrete rc → `Retain` in place; union/`AnyVal` → `CloneBox` so the env holds its own `TaggedVal*`); `lin_closure_release` releases them when the closure is freed. Mutably-captured `var` bindings are unchanged: they store the heap **cell pointer** (shared by reference, ADR-012) and keep their existing borrow-only / `FreeCell` / escaping-cell lifecycle — the env does not own the cell. Scalars need no ownership.

To let the runtime release captures, every closure carries a **capture descriptor** at closure offset 40 (`{ u32 count, u8 kinds[count] }`, a static read-only global): one `CaptureRelease` byte per capture (None / Str / Array / Object / Closure / Tagged). The closure struct grew from 40 to 48 bytes (`CLOSURE_SIZE`); `alloc_closure`/`store_capture_descriptor` centralise the layout, and `lin_closure_release` frees 48 and walks the descriptor (mirroring the recursive element release in `lin_array_release`/`lin_object_release`). Partial-application closures keep borrow semantics with a null capture descriptor. The async thread-transfer path (ADR-027) reads the same descriptor (passed explicitly from the closure, no longer stored at env offset 0) and reuses its codes.

**Rationale**: Captures were **borrow-only** — the env stored a borrowed pointer with no retain, and `lin_closure_release` freed nothing. That is sound only while a closure cannot outlive its captured values' scope. The `safe_callback_depth`/escaping-cell analysis covered that for mutable `var` cells, but immutable value captures had no ownership at all, so a closure that ESCAPES (e.g. returned from a `map`/`filter` callback into the result array) dangled: `map(xs, i => () => i)` then called a thunk returned garbage (`[[object]…]`) because the captured element box had been freed at end-of-iteration and its memory reused. Making the env an owning container, exactly like arrays/objects, fixes this uniformly and reuses the existing store-side discipline (`transfer_into_container` / `own_for_store`).

**Consequence**: `map(xs, i => () => i)` and any escaping capturing closure are now correct. **Performance is unchanged**: the added retain/release pairs are elided by the existing RC-elision pass for the overwhelmingly common non-escaping combinator-callback case (closures created and consumed in one scope) — a before/after benchmark (`benchmarks/closures.lin`, capturing `map`/`filter`/`reduce` over 2M elements) showed no measurable difference, and the full benchmark suite was flat. The cost lands only on closures that genuinely escape, where it is required for correctness. The closure struct is 8 bytes larger (40→48); `CLOSURE_SIZE` in `lin-codegen/src/codegen/call.rs` and the free size in `lin-runtime/src/memory.rs` must stay in lockstep. Verified under ASan (stdlib + every example-project test suite — heavy closure users — show no use-after-free or double-free; the only leak is the pre-existing exit-time top-level-`val` leak, identical for non-capturing `map`).

### `concat` retains copied elements (move-vs-retain split in array element copy)

The same owned-vs-borrowed discipline governs how `concat` copies array elements. When
`lin_array_concat_dyn` copies elements from a **borrowed** source array (the
tagged-element path, `elem_tag == 0xFF`), it **retains** each element's heap payload via
`lin_array_concat_into_retaining`, so the result array and the source array are independent owners.
The non-retaining `lin_array_concat_into` (a raw 16-byte `TaggedVal` move, no retain) is **kept** and
used only where the source is a fresh temp whose ownership is transferred — `concat_dyn`'s
widened-flat path, where `lin_flat_to_tagged_*` boxes raw scalars at `+1` and the temp array is then
`lin_array_free`d (which frees only the struct + buffer, never the element payloads, so the boxes are
correctly *moved* into the result).

The old `concat_dyn` used the move-copy (`lin_array_push_tagged`, raw 16-byte copy
without retain) for **every** path, including borrowed sources. So `concat(a, b)` left `a`/`b` and the
result sharing each element at one refcount; releasing any of them (e.g. `acc = concat(acc, […])` in a
loop, which frees the old `acc`) freed the shared payload out from under the result — a genuine
use-after-free, ASan-confirmed (`heap-use-after-free in lin_string_release`). It was
masked in practice only because string *literals* are interned with immortal refcounts; `concat` of
computed strings/objects corrupted the heap. `lin_array_push_tagged` itself MUST stay non-retaining —
its other callers (`io`/`fs`/`json`/`async_rt`/`frozen` building arrays from freshly-owned values, and
the `map`/`minBy`/`maxBy` element-move convention noted in `lower.rs`) deliberately rely on the move
to transfer ownership; adding a retain there would leak. The fix therefore lives in a *separate
retaining copy primitive* selected per-source-ownership inside `concat_dyn`, not in the shared push.
The move-vs-retain split is the load-bearing invariant: a future change must keep "copy from a
still-live borrowed array → retain; copy from a fresh temp being freed → move". Regression:
`test_concat_fresh_strings_no_use_after_free` (40-iteration growing concat of interpolated strings).
The analogous move-without-retain residual leaks in the `for`/`map` element-shell path (`lower.rs`)
are a distinct, pre-existing issue.

`std/array`'s `append`/`prepend`/`groupBy` follow the same discipline, backed by RC-self-contained runtime intrinsics rather than pure-Lin loops: `lin_array_append_dyn`/`lin_array_prepend_dyn` (`array.rs`) and `lin_object_get_or_insert_array` (`object.rs`), all ordinary `import foreign "lin-runtime"` symbols (ADR-008). `append`/`prepend` **preserve the input's element representation** (ADR-040) — a flat scalar source yields a flat result (coercing the item via `lin_push_dyn` + bulk `concat_into`), a tagged/`AnyVal[]` source yields a tagged result — fixing a latent bug where the old Lin loop allocated a *tagged* array and silently boxed flat bytes. They are hand-rolled (not composed on `concat_dyn`) because `concat_dyn`'s tagged path copies element pointers *without* retaining; the intrinsics instead copy through `lin_push_dyn` (which retains) and retain the item, so the result owns its own +1 per heap element and releases independently. `get_or_insert` does a single hash lookup, retaining the interior group array (or allocating+inserting it) and returning an owned box that `push` mutates in place — making `groupBy` one lookup+push per item.

## ADR-042: Numeric literal suffixes honoured; large bare literals widen, never truncate

**Decision**: Two related fixes to integer-literal typing, both making the implementation match spec §2.6/§21:
1. **Type suffixes are honoured.** `42i8`, `5u64`, `3.14f32` etc. now pin the literal's type, overriding context/default. Previously the lexer recognised the suffix characters but *discarded* them ("we just consume them"), so `1705314600000i64` was an indistinguishable bare `IntLit` that defaulted to `Int32` and **silently truncated** to its low 32 bits (`212583488`).
2. **A bare literal beyond `Int32` widens its default instead of truncating.** With no surrounding context, a suffixless integer literal still defaults to `Int32` when it fits; when it exceeds `Int32`'s range it defaults to the smallest type that *preserves* the value (`Int64`, or `UInt64` for a decimal above `i64::MAX`). It is never silently truncated.

**Why widen rather than error.** An earlier attempt made an out-of-range bare literal a compile error ("annotate or suffix it"). That broke ergonomic, previously-working code: call arguments are inferred context-free first and *then* re-typed to the parameter width (`checker/call.rs`), so `format(1705314600000, …)` (an `Int64` param) legitimately relies on the literal surviving inference. Widening the default preserves the value for that downstream re-typing while still fixing the truncation; a genuinely-too-big-for-any-type case can't arise (the lexer already maps `> i64::MAX` decimals to the `UInt64` bit pattern). A literal assigned where an *incompatible* concrete type is required (e.g. `val x: Int32 = 5i64`, or `[256]: UInt8[]`) is still a hard error — that path was already range-checked and is unchanged.

**Mechanism**: a shared `NumSuffix` enum in `lin-common` is parsed by the lexer and carried on `TokenKind::IntLit`/`FloatLit` → surface `Expr::IntLit`/`FloatLit` (the typed IR already carries a resolved `Type`, so the suffix stops at the checker). `checker/helpers.rs` gains `suffix_to_type`, `default_int_literal_type` (the Int32→Int64→UInt64 widening ladder), and `check_int_literal_fits` (extracted from the old inline range check). `check_expr` keeps context-typing for suffixless literals; a suffixed literal flows through `infer_expr` (typed at its suffix type) and the normal compatibility tail validates it against the expected type. The formatter round-trips suffixes.

**Consequence**: `1705314600000i64` and `val ts: Int64 = 1705314600000` and a bare `1705314600000` all preserve the value; `val x: Int32 = 5i64` is a type error; small suffixed literals (`200u8`) type at their width. Covered by `stdlib/number.test.lin` (suffix preservation + arithmetic round-trip) and integration tests (`test_i64_suffix_preserves_large_literal`, `test_int64_annotation_preserves_large_literal`, `test_bare_literal_overflowing_int32_preserved`, `test_suffix_overrides_expected_context_conflict`). Full suite green; surfaced and fixed during the `std/time` work, where `format(<ms>, …)` first exposed the truncation.

## ADR-043: Cross-module generic instantiation materializes in the IMPORTING module

**Decision**: A generic `val` function (`<T>(x: T): T => x`) defined in an IMPORTED module is monomorphized in the **importing** module's lowering, not the defining one. `lin-compile` threads the already-typed `imported_modules` map into `lower_module_with_imports` → `monomorphize_with_imports`. The pass discovers a call to an imported generic (the importer's `ImportSlot.ty` is a `Function` with a generic TypeVar in its **parameters** — a return-only TypeVar, as on stdlib intrinsic wrappers like `iter: (…) => Iterator<T>`, does NOT count), clones the generic body out of the imported `TypedModule`, substitutes its quantified TypeVars at the concrete call instantiation, **re-homes** the body into the importer, and emits it as a local specialization (`id$Int32`) that the call is rerouted to.

Re-homing (`rehome_imported_body`) rewrites the cloned body's slots: every body-local slot (params, inner `val`/`var`, destructure targets) is remapped to a fresh importer slot (so it can't collide with the importer's own slots or another specialization), and every FREE reference to the origin module's scope is rewritten into an importer-side construct the importer's lowering already resolves — a sibling function/val → a synthesised `TypedStmt::Import` (a `Named` call to `{origin_key}_{name}`), an intrinsic → a merged intrinsic slot, a **thin intrinsic wrapper** (`for = (it,f) => lin_for(it,f)`) → the intrinsic itself (inlined, preserving the polymorphic builtin's concrete-element dispatch), a foreign binding → a `ForeignImport`. An import-of-import resolves to the SOURCE module's symbol, never the intermediate's. Imported modules also monomorphize their OWN sibling generic calls during `lower_import_module` (`monomorphize_import`), keeping ALL generic originals so external importers that don't specialize still resolve the boxed `{module_key}_{name}` symbol.

Two supporting fixes: (1) `subst_expr` now substitutes the declared-type field of statements inside a block (`subst_stmt_types`) — a `var acc: U` in a generic body otherwise kept `ty: TypeVar(U)`, producing a boxed-union cell while the substituted closure that captures it read the concrete type (a misaligned-pointer crash). (2) the checker's `infer_function_with_hints` now surfaces a lambda's CONCRETE body type when the expected return is a quantified generic param (id ≥ 9001), so a higher-order generic call (`mymap(arr, x => x*2)` with `f: (T) => U`) can bind `U` from the lambda body; the bare-TypeVar boxing convention is retained for the AnyVal/`Function` polymorphic-slot case.

**Rationale**: The importer has the full `TypedModule` for every import (not just the signature), so it can see imported generic BODIES — the only place with both the body and the concrete call types. Specializing there avoids touching the imported module's compilation/caching and avoids cross-contamination (each importer derives its own specializations from the cached generic body; the `.lin-cache` stores the TypedModule with the generic body intact, keyed by source hash regardless of how importers instantiate). The no-op invariant is preserved: `module_uses_generic` gates the whole pass, so a module that neither defines nor imports a param-generic function lowers byte-for-byte as before (verified: `benchmarks/array_pipeline.lin` IR is byte-identical to baseline).

**Consequence**: User-defined cross-module generics — including higher-order ones with the `map` shape (`<T,U>(arr: T[], f: (T) => U)`) — specialize to native, unboxed code in the importer (e.g. `id$Int32` is `define i32 @"id$Int32"(i32)`). Verified end-to-end (output + IR proof + ASan, no UAF/leak) and across the cache (two importers using one imported generic at different element types each get correct specializations). **Converting stdlib `map`/`filter`/`reduce` to generic was attempted and DEFERRED at the time**: the specialized bodies are themselves nearly box-free, but (a) the result of a `[]`-plus-`push` build is a *tagged* array while a static `U[]` result type makes consumers read via the *flat* ABI — a representation mismatch — and (b) the per-element boxing at the `lin_for` callback boundary remains (the closure ABI passes a `TaggedVal*`), so the static box count rose and ~20 of the diverse stdlib/example uses regressed. The full flat/zero-box pipeline needed closure-callback ABI specialization — which later landed in ADR-044. stdlib `array.lin` was therefore left `AnyVal`-typed here; the cross-module infrastructure is in place for when that lands.

## ADR-044: Generic `map`/`filter`/`reduce` + a capture-less-lambda inliner — the zero-per-element-box array pipeline (10x at -O2)

**Status.** Accepted. This is the shipped completion of the zero-per-element-box array pipeline.

> **Updated (2026-06-11).** The "a capturing lambda is NOT inlined — it falls through to the
> boxed closure path" restriction below (items 2–3) no longer holds: **capturing literal lambdas
> now also inline at the Layer-1 combinator gate** (`perf/gate-divergence-v2`, re-landed `cbd37826`).
> An earlier admit attempt was reverted as a leak; the real fault was a *stack* overflow (a per-iteration
> `alloca` emitted into the loop body), fixed by hoisting the scratch alloca to the entry block
> (`entry_block_alloca`). A *stored/passed* `Function` value still falls to the boxed closure path; the
> devirtualizable subset of *named* callbacks is attacked separately by Wave C (see ADR-065). The
> hand-rolled per-combinator loop emitters this ADR describes were also unified behind one
> `emit_combinator_loop` scaffold this session (byte-identical; ADR-065) — a refactor under the same
> decision, not a change to it.

**Context (the LINCHPIN goal).** The generics/perf milestone targets ZERO per-element boxing in a
monomorphic array pipeline `range(0,n).map(x=>x*2).filter(x=>x%3==0).reduce(0,(a,x)=>a+x)`. The
blocker is the UNIFORM ALL-PTR BOXED CLOSURE ABI: a closure's stored `fn_ptr` is a `__cls_wrapb_*`
wrapper `ptr(ptr env, ptr boxedArg…) -> ptr boxedRet`, so a combinator calling its callback via
`CallTarget::Indirect` always boxes each element and unboxes the result.

**What shipped.**
1. **Generic signatures** (`stdlib/array.lin`): `map<T,U>(arr:T[], f:(T)=>U): U[]`,
   `filter<T>(arr:T[], f:(T)=>Boolean): T[]`, `reduce<T,U>(arr:T[], init:U, f:(U,T)=>U): U`. At a
   monomorphic scalar call site the checker types the callback param at the concrete element type
   (no input boxing) and the monomorphizer picks the flat (e.g. `$Int32`) specialization.
2. **Call-site combinator-wrapper inline** (`lin-ir/monomorphize.rs`, `try_inline_combinator_wrapper`):
   when a call targets a generic thin intrinsic-combinator wrapper (`map`/`filter`/`reduce`, whose
   body is exactly `lin_map`/… forwarding its params) AND the callback argument is a CAPTURE-LESS
   LITERAL lambda, the call is rewritten in the calling module to a direct `lin_map(arr, <lambda>)`
   (re-homing the intrinsic slot), so the literal lambda is VISIBLE to the intrinsic's IR lowering.
   A capturing lambda or a stored/passed `Function` value is NOT inlined — it falls through to the
   normal closure-call specialization (still correct, just boxed).
3. **Capture-less-lambda inliner in `lower_map`/`lower_filter`/`lower_reduce`** (`lin-ir/lower.rs`,
   `inlinable_lambda` + `inline_lambda_body`): when the callback arg is a capture-less literal
   `Function`, its body is spliced directly into the loop — param bound to the flat element temp,
   body lowered inline — with NO closure alloc and NO per-element box/unbox/indirect call. `reduce`
   additionally carries a CONCRETE-SCALAR accumulator UNBOXED through the loop phi (gated on a scalar
   `result_type`; a union/heap accumulator keeps the boxed AnyVal-phi path). RC: unboxed scalar
   elements/results carry no refcount, so there is no per-iteration box to release.

**The two regressions and how they were solved (correctness-first).**
  - **R1 (`examples/report`):** `validRecords()`/`parseErrors()` ended `…filter(…).map(r=>r["value"])`
    over a `Success | Failure` union; with precise generic `map` the element types as `Record | Null`
    (the union member access is nullable, `filter` does not narrow), not assignable to `Record[]`.
    SOLVED by restructuring the example to be well-typed under precise generics: the pipeline narrows
    the union via an idiomatic `match … has { "type": "success", value } => value; else => …` and
    maps through it. (The narrowing is written inline inside `validRecords`' `.map(…)` callback — a
    multi-arm `match` inside a combinator's parentheses parses fine via offside-rule arm collection,
    commit 286cfd2; no helper indirection is needed. The earlier draft of this note claimed inline
    `match` was impossible under ADR-003/014 indentation suppression — that no longer holds.)
  - **R2 (`sortBy`/`minBy`/`maxBy`/`compact`/`sum`/…):** these stdlib combinators call `map`/`reduce`/
    `filter` internally over `AnyVal[]`; a SIBLING call to the now-generic combinator specialized at
    `$AnyVal` cross-module, where the combinator's owned-array result and the surrounding generic body's
    RC accounting disagreed — a double-release of the intermediate array (capacity-overflow crash).
    SOLVED by keeping those internal callers on non-generic AnyVal helpers (`_mapJ`/`_filterJ`/
    `_reduceJ`, thin wrappers over the same intrinsics). The generic exports still give the zero-box
    fast path at the user's monomorphic call site.

**Two supporting fixes (latent gaps the generic conversion exposed, both general correctness wins):**
  - **Cross-module generic specialization for IMPORTED modules** (`lower_import_module_with_imports`,
    `monomorphize_import_with_imports`): a module that imports a generic AND is itself imported (e.g.
    `examples/report` calling `std/array.reduce`) previously did not specialize its cross-module
    generic calls — they fell to the boxed type-erased original (returns `AnyVal`), crashing a concrete
    scalar use site (`ret i32` vs `ptr`). The import path now monomorphizes with the program's imports
    map, exactly like the top-level importer.
  - **`repoint_call_native` re-coercion**: when a native specialization returns a CONCRETE scalar but
    the checker left the Call's `result_type` as the boxed/erased generic return (the `U` TypeVar
    surfaced as `AnyVal`, e.g. `total = s` with `total: AnyVal`), the Call is wrapped in a `Coerce {
    concrete → original }` so the boxed/unboxed handoff is explicit. Without it the consumer emits
    `store i32`/`ret i32` against a `ptr` slot (a hard codegen type mismatch).

**Result — the HONEST verified release number.** array_pipeline output 1892804906 (unchanged). The hot
map/filter/reduce loops are now FULLY UNBOXED in `main` — flat `lin_flat_array_get_i32`/`push_i32`, a
native `mul`/`srem`/`icmp`/`add`, and the reduce accumulator carried as a native `i32` through the loop
phi — ZERO `lin_box_int32`/`lin_unbox_int32`/closure-call per element. Interleaved RELEASE (`-O2`)
min-of-11, same machine, base vs after: **~328ms → ~33ms = ~10.0x** (verified twice: 10.06x, 9.95x).
This is a real `-O2` speedup, NOT a debug artifact — at `-O2` LLVM cannot elide the boxed closure ABI's
per-element malloc/indirect-call the way it elides cheaper boxing, so eliminating the closure call
itself is what unlocks the win.

**Correctness + safety.** stdlib+examples 59/59; integration 357/0 (isolated). map/filter/reduce
verified over `Int32[]` (flat), `String[]`/`Float64[]` (tagged/flat), `AnyVal[]` (heterogeneous);
capturing lambda → closure path (correct); stored-fn-value callback → closure path (correct); chained
pipeline; non-scalar (array/string) reduce accumulator → boxed AnyVal-phi path (correct). ASan-clean over
the full stdlib+examples leg + flat/tagged/capturing/mixed/sortBy/churn fixtures. No-op invariant: a
non-combinator program's MAIN module IR is BYTE-IDENTICAL to base (only `std/array` differs).

**R2 bug fix — `filter` over an object/heap array double-freed kept elements (the parked segfault).**
The original commit made `filter` produce a result array of the SOURCE's concrete element type. For a
CONCRETE-rc element (object/array/string — e.g. `std/test`'s `Assertion[]`, or any `Object[]`),
`filter`'s keep path pushes the element it READ from the source array via `Push`. For a concrete tagged
element that intrinsic lowers to `lin_array_push_tagged`, which raw-copies the 16-byte `TaggedVal`
WITHOUT bumping the inner refcount (MOVE — correct only for a freshly-owned value). But filter's element
is BORROWED (still owned by the source array), so source and filtered array both referenced the same
object at refcount 1, and releasing both double-freed it → heap-use-after-free (`lin_object_release`),
surfacing as the `examples/*/*.test.lin` segfault via `std/test`'s `results.filter(a =>
a["type"]=="fail")`. Fix: `push_output` takes a `borrowed` flag; `filter` passes `borrowed: true` and
emits a `Retain` first on a tagged concrete-rc push so the result owns its own reference; `map` (pushing
the lambda's freshly-owned result) passes `borrowed: false` and keeps the MOVE. Union elements
(retaining `lin_push_dyn`) and flat scalars (no refcount) need nothing, so the flat-scalar pipeline win
is untouched and the object-array inline win is RETAINED. Verified: stdlib+examples 59/59; integration
357/0; ASan-clean across every example-project test + a `filter`-over-`Object[]` fixture.

**Consequences.** The zero-per-element-box array pipeline ships at a verified ~10x `-O2` speedup.
Generic `map`/`filter`/`reduce` + capture-less-lambda inlining is the mechanism; the internal AnyVal
helpers and the union-narrowing example rewrite keep every heterogeneous/union call site correct; the
import-path monomorphization + native-return re-coercion are general fixes for cross-module generic
calls. Capturing lambdas and stored-fn callbacks keep the (correct, boxed) closure path.

**Absorbs the three staging steps of this saga** — now folded in as the shipped final state:

- **(staging step 1) Flow-typing refinement pins generic combinator element types so alloc-builder bodies emit FLAT arrays.** A generic combinator returns `U[]`, but the only fully-controlled allocation intrinsic, `lin_array_allocate`, infers to the AnyVal-wildcard `Array(TypeVar(MAX))`; monomorphization's `subst` rewrites `U` but never the MAX wildcard, so the allocation stayed TAGGED while a `U=Int32` consumer read it FLAT (garbage). The checker now refines the wildcard element of a fresh `lin_array_allocate` to the function's declared-return element — both for a direct `=> lin_array_allocate(n)` body and for the realistic intermediate-binding shape `val result = lin_array_allocate(n); …; result` — so `subst` pins `Array(Int32)` and `is_flat_scalar` emits a flat allocation matching the flat reader. STRICTLY gated to `lin_array_allocate` (every other `AnyVal[]`-returning call stays tagged); a user annotation on the binding wins. The write uses the representation-aware `lin_array_set`, so producer/writer/reader all agree.
- **(staging step 2) A `AnyVal` argument binds a generic `T[]` param to the AnyVal wildcard, and the import path erases leftover inference TypeVars to AnyVal.** `collect_type_subs` (lin-check) and `collect_subs` (lin-ir) gained `(Array(pt), TypeVar(MAX))`/`(Iterator(pt), TypeVar(MAX))` arms so an `AnyVal` array argument binds `T=AnyVal` (a representation-consistent TAGGED `$AnyVal` monomorph) while an `Int32[]` argument still binds `T=Int32` (FLAT `$Int32`). And `monomorphize_inner` runs every binding through `erase_nonconcrete_typevars`: a leftover/unsolved INFERENCE TypeVar (id `< GENERIC_TV_BASE`) is rewritten to `TypeVar(MAX)` before keying a specialization, so the import path can never emit a `$T<id>` garbage monomorph (which had read/allocated at a bogus element type → capacity overflow / heap corruption). A QUANTIFIED generic id is left untouched so a genuinely-unconstrained param still gets the clean "cannot infer a concrete type" diagnostic.
- **(staging step 3) Route `map`/`filter`/`reduce` through the materializing `lin_*` intrinsics with representation-safe element reads.** Before the inliner landed, the three combinators were first switched from hand-written `for`/`push` loops to thin wrappers over `lin_map`/`lin_filter`/`lin_reduce`, whose lowering allocates a flat output for a flat-scalar result and reads flat only from a PROVABLY-FLAT producer (`is_provably_flat_producer` — a `range`/`map`/`filter`/flat-alloc call or a non-empty scalar array literal); otherwise it reads via the runtime-`elem_tag`-aware `lin_array_get_tagged`, keeping `[]`+push arrays (which allocate TAGGED even when typed `Int32[]`) sound. This step also routes a push into a statically-flat array through `lin_push_dyn`, and fixed three latent bugs the routing exposed: a curried callback at full arity returning a function was wrongly treated as under-application (now disambiguated by arg-count vs declared arity); `emit_index_loop`'s phi back-edge hard-coded the body block (now patched to the block that actually jumps back, needed for filter's keep/skip split); and `collect_type_subs` gained `Array`↔`Iterator` cross-unification so a generic `T[]` param applied to `range(0,n)` binds `T=Int32`. At `-O2` this intermediate step was perf-NEUTRAL on its own (LLVM already elided the cheaper boxing); the real win came only once the closure call itself was eliminated by the inliner above.

**Also absorbs the earlier direct-index-accessor genericization (Phase 6).** A first, conservative pass had already genericized only the **direct-index accessors** — `at: <T>(arr: T[], index: Int32): T`, `set: <T>(arr: T[], idx: Int32, item: T): Null`, `indexOf: <T>(arr: T[], target: T): Int32` — because they read/write a single element through the already-element-type-aware bracket-index path (`arr[i]` / `arr[i] = item`) without allocating or routing the element through an opaque `for`/closure callback, so flat and tagged inputs both stay representation-consistent (no perf delta, pure type-safety). Every *allocating/builder/dyn-fn/numeric/iterator* combinator was deliberately left `AnyVal` at that point precisely because of the boxed-closure-ABI representation mismatch this ADR's inliner later removed — so `map`/`filter`/`reduce` are now generic-and-unboxed, while the numeric reductions (`sum`/`min`/`maxBy`/…) stay `AnyVal` pending a `<T: Numeric>` constraint and the iterable ops live in `std/iter` (ADR-051). The one behavioural note from that pass survives: `at`/`set`/`indexOf` no longer accept a non-array `AnyVal` (e.g. `range(0,10).at(5)` reports `expected Int32[]`); wrap an iterator in an array first.

## ADR-045: `Error` built-in type + `is Error`; `await` enforces Error handling via `T | Error`; first-class `Promise<T>`

> **Update (first-class `Promise<T>`).** The "no nominal Promise type" decision below was later
> reversed: `Type::Promise<T>` is now a first-class opaque handle type, modelled exactly like
> `Shared<T>`/`Stream<T>` (a boxed `TaggedVal*(TAG_PROMISE)` that does not widen to `AnyVal`). The
> change is purely in `lin-check` (variant + compat/zonk/resolve/collect-subs arms), threaded
> through `lin-ir` monomorphize/lower and `lin-codegen` (representation, RC, tagged-array element
> push) the same way `Stream<T>` already is — **no runtime change** (TAG_PROMISE + box/unbox/await
> helpers already existed). The async surface is now precisely typed: `async: <T>(() => T) =>
> Promise<T>`, `await: <T>(Promise<T>) => T | Error`, and `race`/`timeout`/`retry`/`poolAsync`
> carry `Promise<T>` in and out; `std/stream.promise` returns `Promise<Null>`. The codegen
> crash that motivated the original "await, not async" workaround (next paragraph) does **not**
> recur, because `Promise<T>` is its own opaque pointer representation — the union is never applied
> to the promise handle itself, only to the awaited result. The "forgot to `await`" gap noted in
> the **Known limitation** below is now closed: a `Promise<T>` is not assignable to its inner `T`.
> The historical reasoning is preserved unchanged below for context.

**Background — the `Error` type and `is Error`.** `Error` is a built-in type resolving to the
structural shape `{ "type": "error", "message": String }` (`resolve.rs::error_type`) — the
conventional error value (spec §20) and the exact object the async runtime builds when a thunk
faults (`{ "type": "error", "message": <msg> }`). `is Error` (and any `is <ObjectShape>`) lowers to
a **field-presence** check (`HasPattern` on the object's keys) rather than a bare tag check, so it
matches error-shaped objects specifically instead of every object — making the spec's §24.2.2
`match await(p) is Error => … else => …` pattern work. `Error` has no special control-flow behaviour
(§20), so a structural object type is the faithful model — it composes in unions and narrows by shape,
with no new runtime support. (The deeper `is <ObjectType>` validation that supersedes the bare
field-presence check is ADR-036; nested-promise auto-flatten — `await` recursing through a
`TAG_PROMISE` result — is implemented in the runtime per §24.2.3.) The other half of §24.2.2 —
forcing callers to handle an uninspected `Error` — was originally deferred (the whole async surface
was `AnyVal`-typed, with no parametric `Promise<T>`), and **shipped at `await`, not `async`**, as
recorded below.

**Decision.** `await` is typed as a generic `<T>(p: T): T | Error` in `stdlib/async.lin`. It is the
single point where a faulted async computation surfaces as an `Error` value (spec §24.2.2), so it is
also the single point where the `Error` member is injected into the type. The result is a union
`T | Error`, and the *existing* union-assignment check — the same machinery `fromJson` relies on
(ADR-033) — rejects assigning it to a bare target type:

```
val r: Int32 = await(p)   // Error: Expected type Int32, got ?T | { "type": "error", "message": String }
```

To consume the result you must handle the `Error` case (`match … is Error => … else => …`), exactly
as the spec intends. No new checker, codegen, runtime, or intrinsic code was needed; the feature is a
pure stdlib signature change leaning on generics (ADR-043) plus the pre-existing union-vs-bare check.

**Why `await`, not `async`.** The natural reading of the spec ("async wraps its return in `T|Error`")
is *not* codegen-sound here, and an early attempt to type `async` as `<T>(f: () => T): T | Error`
crashed codegen (`Found PointerValue … but expected the IntValue variant` in `boxing.rs`). The reason:
`async`/`poolAsync`/`race`/`timeout`/`retry` all return a **live `LinPromise*` handle**, not a resolved
value — the value only materialises at `await`. A union type forces a boxed-`TaggedVal*` representation
and scalar boxing; applying it to a promise pointer makes codegen try to box the promise *as* its inner
scalar, which is a representation mismatch. So every promise-*producing* wrapper keeps its opaque `AnyVal`
typing (a `LinPromise*` is just an opaque pointer, same as `AnyVal`), and only the promise-*consuming*
`await` — whose runtime result genuinely is a boxed value — carries the `T | Error` union. This still
satisfies §24.2.2 (you cannot use an awaited result without handling the `Error`), which is the rule the
spec actually cares about; it just attaches the union one call later than the prose suggests.

**Why lightweight (no `Type::Promise<T>`).** Introducing a nominal `Type::Promise<T>` would touch
type compat/resolve/zonk/monomorphize, every async intrinsic signature, and codegen boxing — a large,
risky change for the §24.2.2 guarantee alone. The generic-union approach reuses what already exists.

**Known limitation (honest).** Because there is no nominal `Promise<T>` and a promise handle is erased
to `AnyVal`, this enforces *"you must handle the Error after awaiting"* but does **not** catch *"you forgot
to await"* — i.e. using a promise as if it were the value. A real `Type::Promise<T>` would catch the
latter (a promise wouldn't be assignable to its inner type), but at the cost above. This is not a
regression: the previous all-`AnyVal` typing didn't catch the forgotten-await case either. Deferred.

**Narrowing footnote.** Match narrowing does not strip the structural `Error` member from an
`?T | Error` union whose `T` is an unsolved type variable (the awaited value, since the promise is
`AnyVal`). So `match await(…) is Error => … else => result` leaves `result` typed as the full union in
the `else` arm rather than `?T`. Routing the awaited value through an `AnyVal`-typed boundary (a tiny
`(r: AnyVal): Int32 => match r is Error => … else => r` helper) sidesteps this and coerces cleanly; the
concurrency examples and async tests use that helper for happy-path arithmetic. Improving union
narrowing over unsolved type variables is a separate, pre-existing checker concern.

## ADR-046: Test mocking via `replace` + test-lifecycle story (beforeEach/afterEach/beforeAll/afterAll)

**Status.** Accepted.

**Context.** Restructuring `examples/*` into per-module unit suites surfaced two recurring gaps in
the testing story: (1) no way to isolate a module under test from a real dependency (a unit calling
`std/fs.readFile` or a sibling module always hit the real implementation), and (2) no documented
setup/teardown lifecycle. Lin's compile-time, share-nothing model rules out a JS-style runtime
monkey-patch; the design has to fit how imports actually resolve.

**Key enabling fact.** Every call to an exported function lowers to `CallTarget::Named("<sym>")`,
where `<sym>` is derived from the import's RESOLVED module key (`mangle_module_key(path)` +
export name), NOT the surface path. Codegen resolves a `Named` call by a single
`module.get_function("<sym>")`. So `./some/file`, `./file`, and any transitively-importing module
all emit the SAME symbol, and there is exactly one LLVM definition per symbol. `lin test` compiles
each `.test.lin` as its OWN program, so anything scoped to one program is scoped to one test file.

**Decision — mocking (`replace`).**
- Syntax: `import { someExport } from "./some/file"` (brings in the real symbol + its type), then
  `replace someExport = <expr>` at top level of a `.test.lin`. Vals are replaceable too.
- Semantics (**Option A — replace EVERYWHERE**): the `replace` body becomes the canonical definition
  emitted for that export's mangled symbol; the original module's definition of that symbol is
  skipped in this program. Because resolution is symbol-name based, EVERY reference — the test file,
  the module under test, and any transitive importer, however the path is spelled — sees the mock.
  This is the "replaced no matter how you reference it" guarantee.
- The mock body is type-checked against the real export's signature (drift is a compile error); the
  landed cross-module type-import work supplies the real signature.
- Stdlib is mockable: `std/fs.readFile` etc. are ordinary compiled Lin wrappers, so `replace`
  redirects the Lin-API call sites (the C `lin_fs_*` runtime symbol is never reached). Mocking at the
  Lin-API level is the intent.
- NOT replaceable: the polymorphic INTRINSIC primitives (`print`, `map`, `filter`, `reduce`, `for`,
  `length`, `toString`, the async family) — codegen special-cases these, they are not `Named` calls.
  A `replace` targeting one is a compile error.
- `replace` is only meaningful in a `.test.lin`; using it in a `lin build` program is a hard error
  (it would silently swap stdlib in a shipped binary).
- Spies are an ordinary mock closing over a module-level `var`/`Shared` cell (count calls, capture
  args), asserted after the run — no extra framework.
- Accepted tradeoff of Option A: a mock that references its own replaced symbol self-recurses
  (`replace readFile = (p) => readFile(p)` loops); delegation/pass-through to the real impl is NOT
  possible. Chosen for simplicity over Option B (leave the test file's own binding original).

**Decision — lifecycle.** No dedicated keywords; the eager-evaluation model already supports the
common cases, and DI/combinators cover the rest:
- **beforeAll**: a module-scope `val`/statement above the suite. `test(...)` bodies run EAGERLY as
  the `tests` array is built, so module-scope setup runs once before them.
- **afterAll**: statements after `run(s)`. CAVEAT: `run` calls `exit(1)` on failure, so post-`run`
  cleanup does not execute when a test fails. For guaranteed teardown, pass cleanup to a `run`
  variant or run cleanup before `run`. (Future: `run` could return a status instead of exiting.)
- **beforeEach/afterEach + fixtures**: prefer a functional `around`/`withFixture` COMBINATOR over new
  keywords — a wrapper that builds the fixture, runs the body with it injected, and tears down:
  `val withDb = (name, body) => test(name, () => val db = open(); val r = body(db); close(db); r)`.
  This is per-test setup + teardown + dependency injection using partial application and the existing
  model; assertion FAILURES are values (don't skip teardown). True keyword `beforeEach`/`afterEach`
  would require deferring test bodies (store thunks, run setup/body/teardown in `run`) — deferred as
  a later option if the combinator proves insufficient.

**Amendment (#34): generics.** A replaced generic export is never specialised from the original
body. The specialiser keeps the binding registered but marks it force-boxed (in the main module and in
every lowered import, including siblings that call it), so EVERY call goes through the type-erased
boxed fallback: arguments are boxed, the call targets the canonical symbol (the mock), and the result
is unboxed by a `Coerce`. This matters because the mock is lowered with the generic (boxed) ABI;
leaving the call concrete would pass/return scalars in the wrong representation. Previously the
specialised copy was cloned from the original body and silently bypassed the mock (e.g. `replace keys`
ignored for a typed-map argument). A mock for a generic export should be written generically (or match
the export's declared signature); it is not specialised. Non-test builds have no `replace`, the
force-boxed set is empty, and output is unchanged.

**Amendment (#58): cross-module scope.** `replace` is global to the test build (Option A above
stands): every lowered module that imports the replaced export sees the mock, not just the test file
and its same-module siblings. The generic force-boxed marking is derived per lowered module from the
program-wide `replaced_by_path` map (`monomorphize_import_with_imports` receives it for each import),
so e.g. `replace keys` reaches `std/encoding.buildQuery`; covered by
`examples/replace-generic/cross-module.test.lin`. Non-generic replaces already routed every module
through the canonical symbol. The exception is any export the compiler lowers INLINE: lowering redirects calls to an intrinsic or
fused loop keyed on the import symbol (`stream_combinator_intrinsic_name`, `range`/`for` fusion,
`array_op_intrinsic_name`, ...), so they never reach a swapped `Named` definition and a `replace` was
silently ignored, even for the test file's own call. These are `std/iter`'s `map`/`filter`/`reduce`/
`for`/`while`/`find`/`some`/`every`/`take`/`drop`/... /`range`/`length` and `std/array`'s `length`/`push`
(the shared list lives in `lin-common/src/inline_lowered.rs`; `stream_combinator_intrinsic_name` is
built from it and a lin-ir test pins the rest). `replace` of one is rejected at check time ("`<name>`
from `<module>` is lowered inline by the compiler and cannot be mocked with `replace`"). Other
exports (`count`, `repeat`, `cycle`, `iter`, ...) are ordinary compiled symbols and stay mockable. Note
`intersperse`/`dedup`/`zipWith` are in the list because they ARE redirected for a `Stream` receiver.
Non-test builds are unaffected (no `replace`, empty sets).

**Consequences.** Mocking is a compile-time, abs-path-keyed, type-checked symbol override scoped to a
single test program — no runtime cost, no cross-test leakage, works for user modules and stdlib
wrappers alike. Lifecycle leans on Lin's functional/DI grain rather than new syntax. Implementation
spans lin-parse (a `Replace` stmt), lin-check (resolve target symbol, type-check body), and
lin-ir/lin-compile (emit the body under the export's symbol; suppress the original; enforce
test-only + intrinsic/unused diagnostics).

**As implemented.** A few details settled during implementation:
- `Stmt::Replace { name, value, span }` (no `TypedStmt::Replace` — the checker collects overrides
  into a side-channel `TypedModule::replacements`, mirroring `intrinsics`/`exported_types`, so no
  exhaustive-match churn across crates). Lowering emits each mock under the export's canonical
  mangled symbol (`{module_key}_{name}`, or `{sym}__val` for vals); the owning module skips emitting
  that symbol and routes its slot through `import_fn_slots`/`import_val_slots`, so internal sibling
  calls also become `Named` calls to the single mock definition.
- **Test-only gating is by FILENAME** (`*.test.lin`), not subcommand. This is what makes it hold for
  every entry point at once: `lin test` AND the ASan CI leg (which runs `lin build <f>.test.lin`)
  accept it, while `lin build`/`lin run` on a normal program reject it. (A subcommand flag would have
  broken the ASan leg.)
- **Type drift** is caught by an explicit `types_compatible` check after `check_expr` — the
  function-hint path treats expected param types as hints, so an annotation could otherwise override
  them silently.
- **`withFixture` is generic over the fixture** (`<F>(() => F, (F) => Null, String, (F) =>
  Assertion[]) => TestResult`). It was first `AnyVal`-typed, because a generic stdlib export taking
  function params and returning a concrete type hit a monomorphization edge (resolved as a `__val`
  wrapper, link error). That edge is gone; direct calls and the partially applied
  `withFixture(setup, teardown)` form are both covered by `stdlib/test.test.lin`.
- **`run` now delegates to `report`**, the non-exiting variant (`(Suite) => Int32`) added for
  guaranteed afterAll teardown — `run(s) = if report(s) > 0 then exit(1) else null`.
- Worked examples: `examples/processes/` (mock `exec`), `examples/dijkstra/` (mock `std/fs`), and
  `examples/web-server/` (mock `render`) — each replaces a side-effecting dependency in its tests; the feature is
  documented in docs/SPECIFICATION.md §22.8–22.9, docs/STDLIB.md (std/test), and the doc-site
  Testing tutorial.

## ADR-047: Circular imports are a compile-time error — *folded into ADR-052*

> **Folded into ADR-052 (2026 rationalisation).** The hard "any import cycle is a
> compile-time error" rule was reversed for the common case: cyclic *function*
> imports now compile as written via SCC type-checking (**ADR-052**). The parts
> that remain in force are restated there: a genuine **value-init** cycle is still
> rejected (`CompileError::ImportCycle`), and resolution still fails closed with a
> readable chain instead of overflowing the stack.

## ADR-048: `std/template` delegates to minijinja (Jinja syntax; layouts; undefined→empty; render errors→Error)

**Decision**: `std/template` is now backed by the [minijinja](https://crates.io/crates/minijinja)
crate instead of the hand-rolled `${ }` substituter. Template syntax is Jinja-style:
`{{ var }}` substitutions, `{% for %}` / `{% if %}` control flow, and the standard
builtin filter set. This is a **clean break** — the old `${ }` delimiters are gone.
minijinja is added to `lin-runtime` with `default-features = false, features =
["builtins", "serde"]`: `builtins` re-enables control flow + filters (which the
default-off baseline drops); `serde` lets minijinja consume a `serde_json::Value` as
the render context directly. **Undefined / missing variables render as the empty
string** — minijinja's default `Undefined` behaviour; strict/undefined-is-error mode is
deliberately *not* enabled.

**Data bridge**: the runtime already exposes `json::tagged_to_json(tv: *const u8) ->
serde_json::Value`, and minijinja renders against a `serde_json::Value` directly. So
`lin_template_render` is just: resolve the template `LinString` to `&str` →
`tagged_to_json(data)` → fresh `minijinja::Environment` → `render(&ctx)`. The `{}` data
arg may arrive either as a `TaggedVal*(TAG_OBJECT)` or a bare `LinObject*` (the foreign
`{}` param does not force boxing on every path), so the FFI detects the leading tag and
synthesises a stack `TaggedVal(TAG_OBJECT)` for the bare-pointer case before calling
`tagged_to_json` (which only reads tag+payload — it neither frees nor owns the input).

**Error handling (option a)**: the FFI return type changed from `*mut LinString` to a
tagged value `*mut u8` (`AnyVal`), matching the established `readFile`/`lin_fs_read_json`
convention (declared `=> AnyVal` in the `import foreign "lin-runtime"` block, documented
conceptually as `String | Error`). Success boxes the rendered string into a
`TAG_STR` tagged value; a template **syntax error or render failure** returns
`make_error_tagged(...)` → `{ "type": "error", "message": ... }`, discriminated with
`is Error` exactly like other fallible stdlib operations. Typing the wrappers as `AnyVal`
(rather than a literal `String | Error` annotation) is what keeps callers that use the
result directly as a string working unchanged — `out.contains(...)` in the web-server
tests and `writeFile(path, rendered)` in the docs-site builder both rely on the `AnyVal`
wildcard, and a hard `String | Error` annotation would reject those (`Error` has no
`.contains`; `writeFile` wants a `String`). This mirrors how the docs already describe
`readFile` as `String | Error` while its signature is `AnyVal`.

**Ownership**: `lin_string_from_bytes` returns an OWNED (+1) string; that owned
reference transfers into the `TAG_STR` tagged box, and the standard owned-release
lowering contract drops it exactly once. No borrowed-string return path is introduced,
so the recurring owned-vs-borrowed UAF/double-free class does not apply.

**Consequence**: templates gain real loops/conditionals/filters. Migrated `.jinja` files
(`examples/web-server/views/index.jinja`, `docs-site/templates/{page,home}.jinja`) and
all call sites/tests from `${x}` to `{{ x }}`. The "missing key → empty string" change
replaces the old "missing key → `null`". HTML in template variable *values* is passed
through unescaped (the environment uses a non-`.html` template name, so autoescaping is
off) and is not re-parsed as Jinja. Regressions: new `{% for %}` / `{% if %}` /
missing-var / syntax-error cases in `stdlib/template.test.lin`; web-server and docs-site
(44 pages) render verified end-to-end.

### Layout system via minijinja path loader (`render` is file-based)

**Decision**: `std/template` also gains a real layout/inheritance system — `{% extends %}`,
`{% block %}`, `{% include %}` — rather than flat substitution. This is exactly the
capability the old hand-rolled `${ }` engine could not express and was the motivation for
moving to minijinja.

**Why `render` had to become path-based**: template inheritance needs a *loader* — when
a template says `{% extends "base.jinja" %}`, the engine must fetch `base.jinja` by name.
The first cut implemented `render(path, data)` in Lin as `readFile(path)` →
`lin_template_render(string, data)`, i.e. it handed minijinja a single anonymous
in-memory string with no directory context, so `extends`/`include` had nothing to
resolve against. The fix is a second FFI entry point, `lin_template_render_path(path,
data)`, that splits `path` into `(dir, basename)`, sets `env.set_loader(path_loader(dir))`,
and renders the basename. minijinja then lazily loads any referenced template by name
from `dir`. `std/template.render` now calls this directly (no more `readFile` in Lin);
the "file not found" Error is produced by the loader instead of an explicit `readFile`
check, and still surfaces as `{ "type": "error", "message": ... }`.

**`renderWith` stays string-based**: it takes an in-memory template with no source
directory, so it deliberately *cannot* resolve `extends`/`include` — documented as such.
The two entry points are the natural split: inline string vs. file-with-neighbours.

**minijinja features**: this required adding **`multi_template`** (the `{% extends %}` /
`{% block %}` / `{% include %}` statements — gated separately from `builtins`; without it
the parser reports `unknown statement extends`) and **`loader`** (`path_loader`) to the
existing `["builtins", "serde"]` set. Both are pulled in with `default-features = false`.

**Consequence**: the two example projects that use templating now demonstrate proper
layouts instead of duplicated page chrome:
- `docs-site/templates/` — new `base.jinja` holds the shared `<head>`/nav/scripts with
  `{% block body_attrs %}` and `{% block main %}`; `page.jinja` and `home.jinja` shrink to
  `{% extends "base.jinja" %}` + their block overrides (home adds `class="home"` and the
  hero). The builder (`docs-site/builder/main.lin`) switched from `renderWith(readFile…)`
  to `render(path, …)` and now guards the render result as an `Error`.
- `examples/web-server/views/` — `index.jinja` extends a new `base.jinja`, which itself
  `{% include "footer.jinja" %}` to show partials.

Verified end-to-end: `stdlib/template.test.lin` gains an inheritance case (writes
base+child to a temp dir, renders the child); `examples/web-server/template.test.lin`
asserts the base skeleton + included footer appear; the docs-site builder regenerates all
44 pages with the home/regular layouts distinct and no unrendered tags or error objects.

## ADR-049: Affine resource types + move-transfer

**Decision**: A *resource type* — currently just `Stream<T>` (§27.9, ADR-050) — is **affine**: it
may be used **at most once**, and dropping it unused is fine. Resource values cross a thread boundary
by **MOVE** (a pointer handoff, no clone), where transferable JSON-shaped values still cross by deep
**COPY** (ADR-028 Option C, the existing path). Both rules yield **disjoint object graphs** per
thread, so the single-threaded non-atomic refcount (ADR-024) stays sound on both sides.

This completes the transfer model anticipated in ADR-028:

1. **Transferable values cross by deep copy (unchanged).** A JSON-shaped, acyclic, `Function`/
   `Iterator`-free value (the only kind a thunk may capture or return, §24.2) is deep-copied at the
   boundary so each thread owns a private graph. Non-atomic RC is sound because nothing is shared.

2. **Resource values cross by move (new).** A `Stream<T>` cannot be deep-copied — it owns an OS fd and
   a live read position; copying would alias the fd. Instead it is **moved**: the box pointer is handed
   to the worker thread verbatim (no clone, no source-side release), the source binding must never touch
   it again, and the **worker** owns it for the rest of its life and releases it (the RC-drop finalizer,
   ADR-050, runs on the worker). Because the source relinquishes the only reference, the moved graph is
   exactly as disjoint as a copied one — one owner, one thread — so non-atomic RC remains correct without
   atomics. A move is O(1); a copy is O(size). This is the `.promise()` hand-off (§27.9).

**Affine, not strict-linear.** A strict-linear discipline would make *dropping* a resource an error
(every stream must be explicitly consumed). We choose **affine** (use-at-most-once) because the RC-drop
finalizer (ADR-050) already closes the fd deterministically when the last reference goes away, so an
un-consumed stream is not a leak — it is closed at end of scope like any other heap value. Therefore:
- **Double-use is the only hard error.** Using a stream after it has been moved or terminally consumed
  is a compile-time error.
- **Must-use is a WARNING, not an error.** A stream that is built and never drained/awaited is almost
  always a mistake (the pipeline never runs), so the checker warns — but it is sound (the finalizer
  closes the fd), so it does not block compilation.

**The flow-sensitive use-after-move check.** The checker tracks, per local binding of resource type, a
*consumed* flag through the control-flow of a function body. A binding becomes consumed when it is:
passed as an argument (the callee takes ownership), returned, or fed to a terminal/sink op
(`.drain()`/`.promise()`/`.for(...)`/`readText`/`collect`). A later reference to a consumed binding is
the use-after-move error. Branches join conservatively: a binding consumed on *any* path is treated as
consumed afterwards (a use on the other path is still flagged, since the program cannot statically know
which path ran). This is the same shape as the `async` var-capture analysis (ADR-022) — a localized,
flow-sensitive scan over the typed body — not a full borrow checker.

**v1 placement restriction.** A `Stream` value may live **only** in a `val` binding, a function
parameter, or a function return position. It may **not** be stored in an object field, an array element,
or a `var`. This confines the move-checker to *local bindings* with a single static name — it never has
to reason about aliasing through a container or through a mutable cell that two closures share
(ADR-012). The restriction is enforced in the checker (a `Stream`-typed object/array literal element or
`var` initializer is a type error) and is **relaxable later** (container-linearity / region tracking)
without changing the surface API. It mirrors the deliberately-narrow scope choices of ADR-029 (`Shared`
is invariant, never widens to `AnyVal`) and ADR-032 (the structured-decode gate).

**`CAP_MOVE` in the closure-env ABI.** Capture kinds live in two mirrored places that previously stopped
at `CAP_TAGGED=5` (`crates/lin-runtime/src/transfer.rs`'s `CAP_*` family and `lin-ir/src/ir.rs`'s
`enum CaptureRelease`). A resource capture gets a new kind **`CAP_MOVE=6`**. At the thread-transfer
boundary (`transfer_clone_env`, ADR-028/ADR-041) a `CAP_MOVE` capture is **moved, not cloned**: the box
pointer is copied into the worker's env and the source env's slot is **not** released (`release_env_copy`
skips it) — the worker now owns it. `env_is_transferable` accepts a `CAP_MOVE` capture (a resource is
transferable by move even though it is non-copyable). This is the single ABI mechanism that realises the
move at run time; everything else (the affine check) makes it *safe*.

**Rationale**: ADR-028 deliberately left "resource values cross by move" as future work — its Option C
deep-copy is *total* only over transferable types, and a stream is precisely the non-transferable,
single-owner value that copy cannot handle. Move is the natural dual: copy gives each side its own graph
by duplication; move gives each side its own graph by *relinquishment*. The affine check is what makes
relinquishment sound (the source provably never touches the moved value again), and it is the minimum
needed — full linearity (must-use-as-error) buys nothing once the finalizer guarantees cleanup, and a
full borrow checker is far more than local single-owner resources require. The placement restriction
keeps the v1 check tractable by removing aliasing entirely.

**Consequence**: `Stream<T>` is the first affine type; the machinery (consumed-flag flow analysis,
`CAP_MOVE`, the placement restriction) is reusable for any future single-owner OS resource. The
move-transfer path **must** be verified under AddressSanitizer (a `cargo test` pass cannot catch the
UAF/double-free class): a moved stream's fd must close **exactly once**, on the worker, with no
source-side release and no double-free. A program that violates the affine rule fails to compile
(`use of moved value 's'`); a built-but-never-run stream compiles with a `stream is never consumed`
warning. The non-atomic RC hot path (ADR-024) is untouched — `CAP_MOVE` is the only new boundary
behaviour, and it does *less* work than the copy path, not more.

## ADR-050: `Stream<T>` distinct from `Iterator`; `for`/terminal error semantics

**Decision**: A `Stream<T>` is a new **opaque runtime type** — `Type::Stream(Box<Type>)`, sibling to
`Type::Iterator` (`crates/lin-check/src/types.rs`), covariant in `T`, erased to a `TAG_STREAM` box at
runtime — and it is deliberately **NOT** modelled as an `Iterator<T>`. A stream is a lazy pull-graph
over a byte/value source plus an optional push sink; the surface API and semantics live in §27.9. This
ADR records the three semantic choices that make a stream a thing of its own.

**Why a stream is not an iterator.** The iterator protocol (§18.2, ADR-019) is built from four
**pure** state-transition functions — initial-state, continuation predicate, next-state, current-value
— and §18.2.1 even promises restartability by re-running the initial-state thunk. A stream violates
every one of those assumptions:
- It is **effectful**: pulling the next chunk performs a `read(2)` and advances an OS file position;
  there is no pure "current value at this state."
- It is **fallible**: a read can fail mid-traversal (`EIO`, connection reset), which a pure
  `(State) => T` current-value function cannot express.
- It **owns an OS resource** (an fd) with a lifetime, so it is single-owner/affine (ADR-049), whereas
  an iterator is a freely-copyable pure description.

Forcing a stream into the iterator shape would either make the protocol functions impure (breaking
§18.2's contract and the iterator-restartability guarantee) or hide the fd lifetime, so `Stream<T>` is a
distinct opaque kind. It reuses `Iterator`'s *threading* through the compiler (the ~16-file checklist:
types/compat/zonk/resolve, checker, IR lowering/monomorphize, codegen) but never its *protocol*.

**RC-drop auto-close finalizer.** A `TAG_STREAM` box carries the source backend (an fd + read state, or
an adapter node pointing at its upstream). Its **release finalizer closes the fd** when the refcount
reaches 0 if it is not already closed — deterministic cleanup with no GC, exactly the ADR-024 RC contract.
An explicit `close(s)` is **idempotent** (closing an already-closed stream is a no-op) and exists for
callers who want determinism rather than scope-end timing. This is what makes the affine *drop-is-fine*
rule of ADR-049 sound: an un-consumed stream still closes its fd. The finalizer is in the UAF/double-free
class and **must** be ASan-verified (fd closes exactly once).

**`for` over a stream returns `Null | Error`.** A stream is consumed with `.for(fn)` dot-application —
**not** `for…in`, which does not exist in Lin (iteration is always `.for(fn)`/combinators, §18). Driving
a stream to completion can end two ways, so `for` over a stream is typed **`Null | Error`** (unlike `for`
over an array/iterator, which is `Null`, §18.1):
- **EOF ends the loop normally** → the `for`-expression evaluates to `Null`.
- **A read `Error` mid-traversal becomes the `for`-expression's value** → the loop stops and yields the
  `Error`.

So a stream `for` reads like any other fallible op (§25.1):

```txt
val outcome = readStream("in.log").lines().for(line =>
  print(line)
)
match outcome
  is Error => print("read failed: ${outcome["message"]}")
  else     => null
```

The exact ending is **source-kind-dependent**: a file stream that reaches EOF ends with `Null`; a socket
stream whose peer resets ends with `Error`. `lin_for`'s lowering (`lin-ir/src/lower.rs`, `lower_for`)
gains a stream branch that drives the pull-graph and produces the `Null | Error` result.

**In-band error threading through the lazy graph.** The pipeline is a lazy pull-graph; rather than make
every adapter re-check `is Error`, a **poisoned upstream makes every downstream adapter a passthrough**.
The first read error propagates *as data* straight to the terminal op, which surfaces it as the
`Null | Error` (`for`/`drain`) or `Promise<Null | Error>` (`promise`) result. This keeps the chain
fluent — `readStream(p).lines().map(f).filter(g).writeLines(q).drain()` has no error handling at each
step, only at the terminal — and it short-circuits: once poisoned, no further reads or user callbacks
run. It is the stream analog of the §20 value-based error convention: errors are ordinary values flowing
through the graph, not exceptions.

**Rationale**: Keeping `Stream` distinct from `Iterator` preserves the iterator's purity/restartability
contract (which the optimizer and the §18 combinators rely on) while giving effectful, fallible,
fd-owning sources an honest type. The RC-drop finalizer reuses the existing deterministic-RC cleanup
(ADR-024) instead of inventing a lifetime story. Typing `for` as `Null | Error` makes a stream loop obey
the same `T | Error`-handling discipline as every other fallible stdlib op (§25.1, ADR-045), and
in-band threading keeps the fluent API the brief requires without an `is Error` at every adapter.

**Consequence**: `Stream<T>` adds one opaque runtime kind (`TAG_STREAM=19`), one finalizer, and a
stream branch in `lower_for`; it does not touch the iterator path. A stream `for`/terminal that ignores
its `Null | Error` result trips the same union-vs-bare-target check as `await` (ADR-045) when assigned
to a bare type. Distinct from `Shared<T>` (ADR-029, shared mutable, atomic-RC, copy-in/out) and
`Frozen<T>` (ADR-030, immortal read-only): a stream is single-owner, moved not shared (ADR-049). Full
surface spec in §27.9; stdlib API in `std/stream` (STDLIB.md).

## ADR-051: Unified iterable combinators via receiver dispatch (`std/iter`)

**Decision**: The iterable combinators — `map`/`filter`/`reduce`/`for`/`while`/`take`/`drop`/`flatMap`/
`takeWhile`/`dropWhile`/`flatten`/`concat`/`find`/`some`/`every` — plus the iterator constructors
`range`/`iter`/`iterOf` live in **one** module, `std/iter`, and dispatch on the **static
type of the receiver** (arg0): **eager** (a materialised `U[]`) for an `Array`/`Iterator` receiver,
**lazy** (a `Stream<U>` adapter node) for a `Stream` receiver. Terminals over a stream gain an `| Error`
arm (a stream read is fallible). One name, one import, one fluent chain over any iterable source — the
receiver's type picks eager-vs-lazy. This is Lin's first-argument-dispatch philosophy (§4.4) applied to
the combinator set.

**Why this is not a new mechanism.** `for` ALREADY dispatched this way: `lower_for` branched on
`Type::Stream(_)` to emit a stream driver (`Null | Error`) versus the array index-loop (`Null`).
Arrays and iterators were ALREADY unified under one name via a `T[] | Iterator` union param. ADR-051
folds the third source — `Stream` — into a unification that already covered two of three, rather than
inventing function overloading. The combinator name set is **closed** (the fixed builtin list above), so
this is a restricted special-case, not general overloading.

**Mechanism (one dispatch fact, three readers).** The receiver type at a concrete call site drives all
three of:
1. **Return typing** — `streamish_combinator_ret` (`lin-check/src/checker/call.rs`) re-types the
   call-site result when arg0 is *definitely* a stream: adapters return `Stream<T>`/`Stream<U>`
   (keeping the chain lazy for the next link); terminals return `U | Error` (`reduce`),
   `T | Null | Error` (`find`), `Boolean | Error` (`some`/`every`), `Null | Error` (`for`/`while`).
   For an `Array`/`Iterator` receiver the eager array-shaped type flows through unchanged.
2. **IR redirect** — `stream_combinator_intrinsic_name` (`lin-ir/src/lower.rs`) re-routes a
   `std_iter_*` call whose arg0 is `Type::Stream(_)` to the lazy `lin_stream_*` backend, bypassing the
   eager pure-Lin/`lin_map` body entirely.
3. **Affine consumption** — `callee_routes_to_stream_op` keys the use-after-move check on the SAME
   `(module, export)` dispatch fact.

The std/iter wrappers spell their iterable param as the union `T[] | Iterator | Stream` (so a `Stream`
is accepted without the opaque type leaking into a bare `AnyVal` param) and **drop their return
annotations** so the checker-computed receiver-dependent type flows through. The "definitely a stream"
predicate (`is_definitely_stream`) accepts a bare `Stream<…>` or a `Stream<…> | Error` (a source
intrinsic's result), but NOT a mixed `Array | Iterator | Stream` union — a union with a live array
branch keeps its eager return.

**Module boundary — combinators in `std/iter`, array-shaped ops in `std/array`.** The combinators work
over *any* iterable, so they belong to the iterable module. The genuinely array-shaped ops — those that
need a materialised, indexable, ordered array (`push`/`slice`/`set`/`at`/`length`/`reverse`/`sort`/
`sortBy`/`zip`/`unique`/`chunk`/`compact`/`indexOf`/`partition`/`sum`/`product`/`min`/`max`/`minBy`/
`maxBy`/`append`/`prepend`/`scan`/`groupBy`/`countBy`/`arrayAllocate*`) — stay in `std/array`.
`std/iter` is the **lower** module in the dependency graph: it must NOT import from `std/array` (that
would form an `array → iter → array` cycle, a compile-time error, ADR-047), so the two array primitives
its bodies need internally (`length`/`push`) are duplicated there as private thin wrappers; `std/array`'s
own combinator-using helpers import the combinators back from `std/iter`.

**Combinators are NOT dual-exported.** Exporting the same combinator from both `std/iter` and (say)
`std/array`/`std/stream` was **rejected** as confusing — there must be exactly one source of each name.
`std/stream` therefore **stopped exporting** `map`/`filter`/`take`/`for`/etc.; it keeps only
stream-specific ops (`readStream`/`writeStream`/`writeLines`/`drain`/`collect`/`readText`/`promise`/`close`/`lines`/
`linesMax`/`chunks`). A stream pipeline imports its combinators from `std/iter` and its sources/sinks
from `std/stream`.

**Affine subsumption — the prior soundness hole is closed.** The old affine check consumed a stream off
a fragile NAME allowlist (`is_stream_consuming_op`) while the IR moved a stream on ANY streamish-typed
arg; the two lists drifted (`linesMax`/`promise`/`close` slipped through, and `promise` is a cross-thread
UAF locus). Receiver dispatch makes consumption read the SAME fact the dispatch computes: any
definitely-stream value flowing into any stream-dispatched combinator or stream-specific op is MOVED, per
argument (so `concat`'s two stream args are both consumed). The checker, the IR redirect, and the affine
consume-set now read one fact, not three lists, so they cannot diverge. The five adversarial
use-after-move attacks became regression tests (all reject at check time). Cross-ref ADR-049 (affine
resource types + move-transfer).

**v1 limitation — dispatch is at the concrete call site only.** Receiver dispatch fires when a combinator
is called with a *concrete* `Stream` receiver. A stream passed THROUGH a user-defined generic `Iterable`
parameter and combined inside that function stays **array-shaped** (the param is the union, not a definite
stream), so it does not become lazy. This is the safe resolution: the eager array path is always correct;
only the lazy optimisation is forgone. Relaxable later without changing the surface API.

**Rationale**: One combinator vocabulary over arrays, iterators, and streams is the user-facing payoff —
`readStream(p).lines().drop(1).take(4).map(f).reduce(0, g)` reads identically to the array form yet runs
lazily with bounded memory. Reusing the `for` dispatch precedent (a closed name set, type-directed
return) avoids general overloading. Keying affine consumption off the dispatch fact eliminates the
allowlist-vs-IR divergence class outright rather than patching it.

**Consequence**: `std/iter` is a new stdlib module; `std/array` and `std/stream` shed the moved
combinators (existing imports migrate to `std/iter`). New lazy stream backends
(`lin_stream_map`/`filter`/`take`/`drop`/`take_while`/`drop_while`/`flat_map`/`flatten`/`concat`/`while`)
and stream terminals (`lin_stream_reduce`/`find`/`some`/`every`, alongside the existing `lin_stream_for`)
back the lazy arm; each drives-and-consumes the stream on the calling thread, fault-isolated. The
flat-producer recognition (the unboxed-scalar fast path, ADR-044) follows the moved names. Verified on
`feat/streams`: full suite green, ASan clean, all five affine attacks reject. Full stream semantics in
§27.9 (ADR-050); combinator surface in §18; stdlib API in `std/iter` (STDLIB.md).

## ADR-052: Cyclic function imports compile via SCC type-checking (no userland change)

**Decision**: A true import cycle whose cross-module edges are *function* references now compiles
**as written**, with no annotations and no syntax changes. Import resolution in `lin-compile`
(`pre_resolve_imports_from_ast`) no longer rejects on a back-edge. Instead it: (1) loads the whole
import graph up front (`build_import_graph`, keyed by stable module identity, recording every
path-string spelling each module is reached by); (2) decomposes it into strongly-connected
components (`tarjan_sccs`, emitted in reverse-topological order); (3) resolves a singleton SCC with
no self-edge through exactly the old per-module path (`resolve_singleton`, incl. the `.lin-cache`
fast path); and (4) type-checks a true multi-module (or self-importing) SCC together via
`check_scc`. A genuine **value-init** cycle is still rejected.

`check_scc` is a two-pass seed-and-recheck fixed point:
- **Phase 1** checks each member against the already-resolved `cache` — a peer not yet checked
  falls back to a fresh TypeVar at the existing import-binding seam (`checker/stmt.rs` Import arm),
  yielding a provisional `ModuleSignature` for every member.
- **Value-init guard** (between the phases, using the Phase 1 signatures to distinguish function
  from eager-value peer exports): a top-level non-function `val`/`var` whose initialiser reads a
  peer export that is itself a *non-function value* is unbreakable module-init recursion (spec
  §7.3) → `CompileError::ImportCycle`. Binding/calling a peer *function* is fine (resolved by
  symbol, never recomputed at init).
- **Phase 2** re-checks each member with all provisional peer signatures seeded into `import_types`
  (`check_module_with_seeded_imports`), so a cross-module call resolves to a peer's
  *Phase-1* provisional type. This grounds a member whose return type is locally determinable
  (a literal/annotation in its own body); it does **not** ground one whose return type flows
  *through* a peer call — see the boundary-soundness gap under **Known limitation**.
The Phase 2 modules are registered; cyclic members are never read from `.lin-cache` (their type
depends on peers), though their `.sig` is persisted for out-of-SCC dependents.

**Rationale**: The codegen/IR layer was already cycle-ready — imported functions are called by
mangled `Named` symbol resolved at link time, and codegen pre-declares all symbols, so a back-edge
needs no special lowering. The only barrier was the front-end's hard reject plus per-module checker
isolation (ADR-007). The fresh-TypeVar fallback at the import-binding seam is the hook that makes
seed-and-recheck work without sharing a checker (no ADR-007 break). Per-path-string registration is
preserved (each spelling gets its own compiled copy + mangled symbols, matching long-standing
absolute-vs-relative behaviour).

**Consequence**: Mutually-recursive functions across modules — including chains of 3+ modules —
compile and run correctly with zero userland annotations (the runtime calls the real symbol, so
results are always right). The entry module may itself participate in a cycle (its body is then also
emitted under the import-mangled symbol a peer calls; a duplicated definition, code-size only).
Regressions in `crates/lin/tests/integration.rs`:
`test_cyclic_imports_mutual_recursion_unannotated`,
`test_cyclic_imports_value_init_cycle_still_errors`,
`test_circular_import_function_reference_compiles_not_stack_overflow` (the former
reject-expectation, repurposed), `test_diamond_imports_are_not_false_cycles`.

**Known limitation (boundary-soundness gap)**: the SCC fixed point is a single re-check, not
iterated to convergence, and the trigger is *whether a return type flows through a peer call* — not
hop-count. A cyclic export whose body returns a locally-determinable value (literal/annotation, even
inside a cyclic module) infers correctly. But a cyclic export whose return type depends on a peer
call ends up with a **permissive/unsolved type at the module boundary**: its consumers get no return
type, so `val k: Int32 = peerRecursiveFn(x)` type-*checks* even when the function returns `String`.
Verified: in an `a→b→c→a` cycle where `fromC = (n) => if n==0 then "done" else fromA(n-1)`, binding
`fromA`/`fromB`/`fromC`'s result to `Int32` *or* `Bool` is wrongly accepted; the same `fromC` outside
any cycle correctly infers `String` and rejects `Int32`. This is a **missed-error soundness gap, not a
miscompile** — runtime behaviour is correct because codegen calls the real symbol. The fix is to
iterate Phase 2 to a fixed point (re-seed with each round's signatures until they stop changing), or
to fail closed by *requiring* an explicit return annotation on a peer-call-dependent cyclic export.
Not yet done; tracked as follow-up.

## ADR-053: Optional 0-based index parameter on iterable combinators

**Decision.** The iterable combinators expose an OPTIONAL 0-based `Int32` **source** index as a
trailing callback parameter (`(item, i) => …`; `reduce`: `(acc, item, i) => …`), the JS
`forEach((item, idx) => …)` model. A 1-arg (reduce: 2-arg) callback stays valid and unchanged — the
index is opt-in by arity, fully backward-compatible. Scope: `for`/`map`/`filter`/`reduce`/`while` and
the derived `find`/`some`/`every`/`flatMap`/`takeWhile`/`dropWhile` plus `std/array`'s `partition`.
The index is always the **source** position (even for `filter`/`takeWhile`/`dropWhile`, whose output
position differs). EXCLUDED: the key-extractor/aggregator combinators `sortBy`/`minBy`/`maxBy`/
`groupBy`/`countBy` (element position is meaningless to a key function); and **streams** — the runtime
`Stream` combinators keep 1-arg callbacks (a pull-driven stream has no materialised source position).

**Type system.** The enabling rule is **arity-width subtyping** on callbacks (spec §5.8): a function
value declaring FEWER parameters is assignable where MORE are expected, provided the extra expected
trailing parameters are all `Int32`. This is deliberately tight — it does not open arbitrary arity
subtyping; a value with more parameters than expected, or extra non-`Int32` expected parameters, still
rejects. The intrinsic signatures (`lin_for`/`lin_map`/`lin_filter`/`lin_while`/`lin_reduce`) declare
the index param `Int32`; an unannotated index param infers `Int32` via the existing bidirectional
hinting, an explicit `Int32` annotation is allowed, and any other annotation is a clear compile error.

**Lowering — two tiers.**
- **Tier A — intrinsic combinators** (`for`/`map`/`filter`/`reduce`/`while`) are codegen-inlined LLVM
  loops (`emit_index_loop`, `lin-ir/src/lower.rs`). The loop counter already exists; it is narrowed
  Int64→Int32 (a `Coerce`/`trunc`) and passed as the trailing callback argument. The inline fast path
  (ADR-044) is **preserved** — no closure, no thunk; a 1-param inline lambda simply ignores the
  surplus index temp (`inline_lambda_body` binds by the lambda's own param count, and the dead
  narrowing temp is DCE'd).
- **Tier B — derived combinators** are pure-Lin wrappers that call `f(item, idx)` with a threaded
  counter. They re-type their callback param to the indexed form and operate on **`AnyVal` elements**
  (matching their original `arr: AnyVal` shape — keeping the boxed monomorphization unchanged).

**In-place adapter (not a thunk).** When a user passes a SHORTER callback, the checker PADS the typed
lambda with synthetic unused trailing `Int32` parameters (`infer_function_with_hints`), so the compiled
closure actually has the arity the caller invokes it with. This is the "adapter" the design called for,
done in place: no wrapper-closure allocation (which would defeat the Tier-A inline), and it makes the
Tier-B `f(item, idx)` call always match the closure's true arity. As defence-in-depth, the boxed
closure-call helpers (`call_body_closure`/`call_body_closure_with_elem_boxes`) TRUNCATE their argument
list to the closure's declared arity, so a 1-param closure value reaching there is never over-called
(the one ABI hazard — a 1-param closure called with 2 args is UB).

**No runtime/ABI change.** `lin-runtime` is untouched; the stream combinators keep their 1-arg ABI.

**Inference note.** A `for`-style callback whose expected element param is the `AnyVal` wildcard
(`TypeVar(MAX)`) binds the param DIRECTLY to `AnyVal` rather than to a fresh inference var. Minting a
fresh var there left an ambiguous element (a `[]`+push array) unsolved and defaulted to the wrong
scalar (surfaced as an `i8` element — a real regression caught by the pool stress test). This matches
the prior opaque-`Function` behaviour; a non-MAX generic `T` (map/filter's element) still mints a fresh
var so the receiver can pin it.

## ADR-054: Richer FFI — `Ptr`(=Int64) + `$ORIGIN` rpath + `std/ffi` raw-memory island

**Decision**: Pure Lin can drive a vendored C shared library through three cooperating pieces, none
of which extend the type system or codegen with a new pointer kind:

1. **`Ptr` is a zero-cost alias to `Int64`** (`lin-check/src/resolve.rs`: `"Ptr" => Ok(Type::Int64)`).
   A pointer/handle crossing the FFI boundary is just a 64-bit scalar — never refcounted, ABI-identical
   to a C `void*`, and freely passed back into another foreign function. It is purely a *documentation*
   alias at the source level.
2. **`std/ffi`** (`stdlib/ffi.lin` over `crates/lin-runtime/src/ffi.rs`) is a small "island" of unsafe
   raw-memory primitives — `cstr`/`withCstr`/`alloc`/`free`/`peek*`/`poke*` — for marshalling `String`
   arguments into NUL-terminated C strings and reading/writing fixed-layout structs returned through a
   `void*` out-param. `withCstr(s, body)` is the recommended leak-free idiom: allocate, run the
   callback, free, return its result. Bare `cstr` does not free (the caller owns the buffer) for the
   case where the C API retains the pointer.
3. **Auto `$ORIGIN`-relative rpath** (`lin-compile` `fn link`): for each foreign `.so`/`.dylib` the
   linker is given `-Wl,-rpath,$ORIGIN/<relpath-from-binary-dir-to-so-dir>`, computed with a small
   pure-Rust `relative_path` helper (no `pathdiff` dependency). The link runs via `std::process::Command`
   (no shell), so `$ORIGIN` reaches the ELF dynamic loader literally; `readelf -d` confirms RUNPATH
   carries a literal `$ORIGIN`. The produced binary + co-located `.so` are therefore **relocatable** —
   move both together and the library still resolves at runtime with no `LD_LIBRARY_PATH`.

**Rationale**: The goal was a keystone proving Lin can talk to real C libraries (SDL-shaped) without
adding a foreign-function bindgen, a GC-visible pointer type, or system-path linking. Keeping `Ptr` an
`Int64` alias means zero churn across the ~20 exhaustive `Type` matches in check/IR/codegen, and the raw
primitives live entirely behind a stdlib wrapper over existing `lin_*` runtime symbols.

**Rejected alternatives**:
- **A distinct `Ptr` newtype `Type` variant** — would let the checker forbid arithmetic on raw handles,
  but buys no runtime benefit and fans a new case across every exhaustive `Type` match in the
  compiler. Rejected; the alias is sufficient for the prototype. (A future opaque newtype remains a
  possible follow-up purely for checker ergonomics.)
- **System-path linking (ldconfig / `LD_LIBRARY_PATH` / absolute rpath)** — rejected in favour of a
  *vendored* `.so` reached by a `$ORIGIN`-relative rpath, so a built artifact is self-contained and
  relocatable. An absolute canonicalized rpath remains only as a **fallback** when a relative path
  can't be expressed (different mount / no common ancestor): robust but not relocatable.

**Consequence**: `examples/sdl/` is a two-demo "SDL game" project (`bounce.lin`, `ai_worker.lin`)
that drives the **real SDL3 C ABI** (`SDL_Init`/`SDL_CreateWindow`/`SDL_RenderFillRect`/
`SDL_PollEvent`/`SDL_RenderReadPixels`/…) from pure Lin via `Ptr` handles, a `withCstr` `char*` title,
and an `SDL_FRect` built with four `pokeF32`. Each demo runs a FIXED frame count and self-terminates
(headless SDL3 emits no scripted quit event), then PROVES rendering actually happened by reading a
pixel back with `SDL_RenderReadPixels` — peeking the returned `SDL_Surface`'s `pixels`/`pitch` fields
and asserting the drawn pixel's exact color (XRGB8888 channel order decoded from the surface `format`).
A **real, vendored `libSDL3.so` 3.4.10** (built headless with `SDL_UNIX_CONSOLE_BUILD`, ~2.9 MB,
committed with its `libSDL3.so → .so.0 → .so.0.4.10` soname symlink chain) is linked by relative path;
the binary records `NEEDED libSDL3.so.0` and finds it via the `$ORIGIN` rpath. `ai_worker.lin` adds an
`async` PURE worker (a `World` snapshot deep-copied in, a planned point deep-copied back) to show that
SDL handles stay on the main thread while only values cross the share-nothing boundary. The integration
tests `test_sdl_bounce_headless` / `test_sdl_ai_worker_headless` build each demo and run the binary from
another cwd with `LD_LIBRARY_PATH` cleared and `SDL_VIDEODRIVER=dummy`, proving the rpath chain
end-to-end against the real library. `stdlib/ffi.test.lin` covers the raw-memory helpers and `withCstr`
without needing `lin build`.

**macOS relocatability**: now handled. The rpath token is platform-selected via `cfg!(target_os = "macos")`
— `@loader_path` on macOS (`$ORIGIN` is meaningless to dyld), `$ORIGIN` on Linux. Because an
executable records a dylib's own `install_name` (LC_ID_DYLIB) rather than the linked path, the rpath
is only consulted when that reference is `@rpath/<leaf>`; after a successful link on macOS we do a
best-effort `install_name_tool -change <recorded> @rpath/<leaf> <exe>` (recorded path found by
parsing `otool -L`, matching by leaf incl. soname-versioned variants), and skip silently if the
tools are missing or the entry is already `@rpath/...`. Validated by
`test_ffi_vendored_shared_lib_relocatable` (builds its own dylib with `-install_name @rpath/...`) on
the macos-latest CI leg. The committed SDL3 lib remains a Linux x86-64 ELF, so the SDL demo tests are
Linux-gated.

**Known limitations**: The
vendored SDL3 is Linux x86-64, software-rendered via the dummy driver (proves the ABI + rasterisation,
not GPU output). `withCstr` leaks its buffer only if the callback faults (Lin has no try/finally). A
real bindgen / struct-layout DSL is future work — struct offsets are hand-computed by the programmer
today.

## ADR-055: Typed index-signature object type `{ String: T }` backed by a hashed `LinMap`

**Decision**: Add a typed *index-signature* object type `{ String: T }` (Option A of the
now-retired `typed-map-index-signature` proposal; this ADR is the surviving record) — an object used
as a dictionary with arbitrary String keys all mapping to value type `T`. It is a **new `Type` variant** (`Type::Map(Box<Type>)`,
surface `TypeExpr::IndexSig`) distinct from the fixed-field `Type::Object` record, and is backed at
runtime by a **distinct hashed container `LinMap`** (open-addressing, FNV-1a, linear probing) giving
**O(1) average** lookup/insert — *not* the O(n) association-list `LinObject`.

Surface and checker rules:
- `m[k]` yields `T | Null` (the §6.1 safe-bracket missing-key rule); `m[k] = v` requires `v : T` and
  `k : String`.
- An empty `{}` literal infers `{ String: T }` from its annotated context (binding target / return
  type), else stays a fixed record. A non-empty string-keyed literal checked against a `{ String: T }`
  context produces a `LinMap` whose values are each checked against `T`.
- No implicit `AnyVal → { String: T }` coercion: a `Map` target is a *structured decode* in user code
  (`compat::requires_structured_decode`), so a raw `AnyVal` must go through `fromJson`/narrowing,
  exactly like a structured record (parity with §6.3 / ADR-045). The trusted stdlib stays lenient.
- A `Map` is its OWN type — not structurally compatible with a fixed `Object` in either direction
  (`compat.rs`), covariant in `T` (`Map<U>` → `Map<T>` when `U` compat `T`).
- `is`/`has` against an index-signature type is **disallowed** (the cheaper v1, as the proposal
  permits) — and it falls out for free: an `is`/`has` pattern parses only a `Pattern::TypeName`
  (a bare identifier), so `{ String: T }` is simply not spellable in pattern position.

**Alias keys (follow-up).** The key position originally required the *literal* identifier `String`,
hardcoded in the parser. This was relaxed so the key may be **any type alias that resolves to
`String`** (`type StopID = String` ⇒ `{ StopID: T }`). The parser now recognises the index-signature
form on *any* bare `Ident` followed by `:` (records use quoted-string keys, so the two forms stay
disjoint) and parses the key as a full type-expr; `TypeExpr::IndexSig` carries that key type-expr
(it was value-only before). The "key must be `String`" check **moved from parse time to resolution
time** (`resolve.rs`), where aliases are expanded with the same cycle-visiting set — a key resolving
to anything but `Type::Str` is `Map key type must be String, but it resolves to <T>`. The key
type-expr is preserved (not collapsed to `String`) so the formatter round-trips the alias the user
wrote. Underlying key type is still `String`-only; this is purely a spelling/aliasing convenience.

**Literal-union key ⇒ fixed-record sugar (follow-up).** The resolution-time key dispatch was
extended with a second accepted shape: a key that resolves to a **closed string-literal union**
(or a single `StrLit`). `{ DayOfWeek: Boolean }` where `type DayOfWeek = "Monday" | … | "Sunday"`
is **sugar** that expands to the fixed record `{ "Monday": Boolean, …, "Sunday": Boolean }` — one
field per literal, all of the value type. This is *not* a `Map`/`LinMap`: it resolves to an
ordinary `Type::Object` (unsealed, exactly like an inline object-literal type; the named-type
unfold path seals it when it is a `type T = …` body, so `named ⇒ sealed` is inherited) and is
structurally identical to the hand-written record — assignable both ways. The three key shapes are
disjoint and dispatched in `resolve.rs`'s `IndexSig` arm purely on what the (alias-expanded) key
resolves to: `String` → dynamic `Map`; a closed `StrLit`-union → fixed record; anything else →
`Index-signature key type must be String or a union of string literals, but it resolves to <T>`.
The expansion composes with the total-literal-key index rule (ADR-035 / the safe-bracket §6.1
exception): indexing the expanded record by a key of the *same* literal union covers every field,
so the read is provably total — `calendar[dow] : Boolean`, no `| Null`. **Caveat (deliberate):** the
meaning of `{ K: V }` therefore depends on `K`'s definition (a `String` alias → map; a literal-union
alias → record); these have different runtime representations, so refactoring a key alias between
the two silently flips the type. The overload was chosen over a distinct mapped-type syntax
(`{ [K in U]: V }`) because it is a single additive resolver branch that turns a former *error* into
a record (no existing valid program changes meaning); the explicit syntax is reserved for if/when
key-dependent value types are wanted.

**Backing-representation choice — a distinct `LinMap`, values boxed-but-hashed.** A separate
container (rather than retrofitting a hash side-index onto `LinObject`, the #4b
`hashed-json-object.md` route) **sidesteps the inline `MakeObject` codegen ABI constraint** entirely
(the inline literal path GEPs `LinObject` at `entries@16`, 24-byte stride; `LinMap` is opaque to
codegen — every access goes through `lin_map_*` FFI). Each `LinMap` slot stores
`(key: *mut LinString, value: TaggedVal)` — values **boxed inside the 16-byte TaggedVal exactly like
`LinObject` entries**, so the refcount discipline (retain on store, release on overwrite/free) is
the byte-for-byte proven `object.rs` discipline; only the *lookup* changes from a linear scan to a
hash probe. This was chosen deliberately for **correctness margin**: the recurring UAF/double-free
bug class lives in exactly these value RC paths, and reusing the proven discipline keeps the risk in
the (well-tested) hashing logic, not in novel value ownership. The map's `refcount` sits at offset 0
(u32), so the generic `lin_rc_retain` works for it unchanged.

**Flat-scalar value unboxing — IMPLEMENTED (follow-up, was deferred from v1).** When the value type
`T` is a *flat scalar* (the `is_flat_scalar` set the codebase already unboxes for flat scalar arrays:
`Int8/16/32/64`, `UInt8/16/32/64`, `Float32/64` — Bool excluded, as for flat arrays), the value is
stored **unboxed**: the raw scalar lives **inline in the slot's existing 16-byte `TaggedVal`**
(`tag` = `T`'s boxed-scalar convention, `payload` = the raw scalar bits), with **NO per-value heap
box, NO refcount, and NO box-shell to free**. No `LinMap`/`Slot` layout change was needed and the
runtime container is untouched — the change is entirely in **codegen**:
- *Store* (`emit_map_set`, and the `MakeObject` map-literal path): marshal the scalar through a
  **stack** `TaggedVal` (`build_tagged_val_alloca`) instead of a heap `box_value` + `tagged_release`,
  exactly as a flat scalar **array** slot is written. `lin_map_set` copies the 16 bytes inline and
  `retain_tagged_payload` is already a no-op for a scalar tag (`_ => {}` arm), so the proven set/
  overwrite/free/grow/keys/values/entries RC discipline stays byte-identical — there is simply
  nothing to retain or release for a scalar payload.
- *Width-normalisation*: the value is first coerced (`compile_ir_coerce`) to `T`'s representation, so
  a narrower source (an `Int32` variable stored into a `{ String: Int64 }` map) reads back
  `T`-correct (signed-extended to Int64, `is Int64` matches), **fixing** the v1 width limitation
  noted below.
- *Missing-key / `T | Null` representation*: presence is tracked **solely by the slot's `key`**
  (`key.is_null()` = empty slot), entirely independent of the value bytes — so unboxing introduces no
  sentinel ambiguity. `m[k]` is typed `T | Null` (a union), so codegen returns the **borrowed
  interior `&slot.value`** (a `TaggedVal*`) verbatim — null pointer for a missing key (→ language
  `Null`), or the inline scalar `TaggedVal` for a present key. Because the union result of a
  projection is *not* `is_rc_type`, the IR treats it as a borrowed interior pointer (identical to the
  established `lin_object_get` projection contract) and never retains/releases it — which is trivially
  sound for a scalar (no inner heap payload). `match m[k] is Int64 => …` unboxes by reading those
  bytes via the normal tag-dispatch. **Verified under AddressSanitizer**: the flat-scalar store/
  lookup/keys/values/entries/free path is corruption-clean (no UAF/double-free/overflow), and a
  String-valued map exercising the unchanged boxed path leaks identically — i.e. the only ASan
  finding (a `var`-local map not released at recursive-function scope exit) is **pre-existing and
  representation-independent**, not introduced by unboxing.

**Dynamic vs typed dictionaries.** This ADR adds the *typed* `{ String: T }` surface form (fidelity +
a value type that flows through the stdlib), backed by `LinMap`. The *untyped* `{}` / `AnyVal`
dictionary is also O(1): after the representation reset (ADR-069) open objects are themselves backed
by `LinMap` (a SwissTable), so dynamic-key lookup is O(1) by construction. (An earlier intermediate
step, ADR-056, bolted a lazy hash side-index onto the old association-list `LinObject`; that struct
and its side-index were removed in the reset — ADR-056 is superseded.) Code that wants a typed
dictionary uses `{ String: T }` and additionally gets an unboxed scalar payload.

**Stdlib.** `std/object`'s `keys`/`values`/`entries` are made **tag-aware** (new runtime bridges
`lin_keys_any`/`lin_values_any`/`lin_entries_any` dispatch on the boxed value's tag — TAG_OBJECT →
`LinObject`, TAG_MAP → `LinMap`), so the SAME functions work over both an `AnyVal`/`{}` record and a
typed map. `length`/`isEmpty` likewise handle TAG_MAP (`lin_map_length`, `lin_length_dyn`). The
constructor cluster (`fromEntries`/`merge`/`pick`/`omit`/`mapValues`) stays on the `AnyVal`/`LinObject`
representation (a map and a record are different runtime containers; silently re-routing them would
change behaviour) — they remain `AnyVal`-typed and unchanged. *(Later: ADR-086 made `keys` generic
over `K[]`, and ADR-090 made `values`/`entries`/`fromEntries` generic over the native `K`/`V` and
REMOVED the `lin_values_any`/`lin_entries_any` bridges; `lin_keys_any` remains for
`merge`/`pick`/`omit`/`mapValues`.)*

**Performance (microbenchmark `benchmarks/map_index_signature.lin`, insert+lookup of N distinct
keys, debug-built compiler / O2 output):**

| N | `{ String: T }` (LinMap) | `AnyVal` object (assoc-list) | speedup |
|------:|------:|------:|------:|
| 10000 | 18 ms | 1824 ms | ~101x |
| 20000 | 35 ms | 5664 ms | ~162x |
| 40000 | 76 ms | 26920 ms | ~354x |
| 80000 | 308 ms | 151969 ms | ~493x |

The map roughly doubles as N doubles (linear); the `AnyVal` object roughly quadruples (quadratic). At
N=200000 the `AnyVal` version exceeds 120 s while the map finishes in ~0.4 s.

**Flat-scalar unboxing — measured delta.** A value-churn microbenchmark
(`benchmarks/map_flat_scalar.lin`: an `{ String: Int64 }` map, 64-key set × 100k rounds of overwrite
+ read-back, debug-built compiler / O2 output, median of 7) goes ~5575 ms (boxed) → ~5314 ms
(unboxed), about **5% faster** — the unboxed store does NO heap box allocation, NO box-shell free, and
NO value refcount, vs a `lin_box_int64` + `lin_tagged_release` per store on the boxed path
(confirmed in the emitted IR). The win is bounded because the dominant per-store cost is the
non-inlined `lin_map_set` (hash + probe) and the small-integer box cache already makes scalar boxing
cheap; the structural payoff is **zero value heap traffic / zero value RC** for scalar maps plus the
width-correctness fix above (the boxed path mis-tagged an `Int32`→`{String:Int64}` store, reading
back as `Int32` and yielding wrong results under an `is Int64` match; the unboxed path widens to `T`
and reads back correctly).

**Rejected alternative — a nominal `Map<K, V>` container (Option B).** More powerful (non-String
keys, cleanly separates dictionaries from records) but a larger surface (new literal/constructor
syntax, `for`/destructuring/equality interactions) and a discoverability footgun (users reach for
`{}` first). The index-signature form is the smaller change, tightens the already-discoverable `{}`
type, and is exactly the String-keyed shape the RAPTOR maps need. Non-String-keyed maps can be
revisited later as an addition.

**Known limitations / follow-ups**: a flat-scalar value `T` is now stored **unboxed** and reads back
`T`-width-correct (see "Flat-scalar value unboxing" above — both the old "values are boxed" and the
old "an `Int32` stored into a `{ String: Int64 }` reads back tagged Int32" limitations are now
resolved for flat-scalar maps). A **non-scalar** `T` (String/Array/Object/nested-Map/union) is still
stored boxed (the proven `object.rs` value RC discipline). `fromJson<{String:T}>` is not a v1 decode
target (the decoder produces a `LinObject`, not a `LinMap` — the descriptor writer treats `Map` as
accept-any only for match exhaustiveness); `keys`/`values`/`entries` over a map are hash-order, not
insertion-order. A `var`-local map that goes out of scope inside a recursive function is not released
at scope exit (a **pre-existing**, representation-independent IR-lowering gap — reproduces on the
boxed String-valued path too; unrelated to unboxing).

## ADR-056: Large `AnyVal` objects get a lazy O(1) hash side-index — *superseded*

> **Superseded by ADR-055/ADR-069 (2026 rationalisation).** This added a lazily
> built open-addressing hash *side-index* bolted onto the old association-list
> `LinObject` (fields appended at byte offsets ≥ 24; `lin_object_get`/`_set`/
> `_release`). The representation reset (ADR-069) **deleted `LinObject`/`TAG_OBJECT`
> entirely**; open objects and `{ String: T }` are now backed by `LinMap`, a
> SwissTable that is O(1) by construction (ADR-055). The side-index mechanism no
> longer exists; its goal — O(1) dynamic-dictionary lookup with no surface change —
> is now intrinsic to the map representation.

## ADR-057: Sealed records — unboxed struct layout for named record types

**Decision**: A **named** record type (`type T = { … }`) is *sealed*: its runtime
values are laid out as an **unboxed, constant-offset struct** instead of the
uniform boxed, refcounted, string-keyed `LinObject`. Crucially, this changes
**representation only** — type **compatibility stays structural**. A wider or
`AnyVal` value is still assignable where `T` is expected (§5.9 width subtyping is
unchanged); at that boundary it is **projected** by a *non-mutating copy* into a
fresh sealed value holding exactly `T`'s fields. The source is untouched and
keeps any extra fields in its own scope.

This is what makes a fixed-offset layout *sound* under width subtyping: a value
of a named type is **never reinterpreted in place** as a different layout — it is
always copied into the canonical layout at the boundary — so a given named type
always has exactly one physical layout, and field offsets are unambiguous.

Layout (all in `crates/lin-runtime/src/sealed.rs`): `[ u32 rc | u32 size | u64
desc_ptr | fields… ]`. Scalar fields are stored inline at natural-aligned byte
offsets (declaration order); heap fields (String/Array/nested-sealed) are 8-byte
owned pointer slots. `desc_ptr` points at a static, codegen-emitted **field
descriptor** `{ count, {offset, kind}* }` listing the heap fields — it reaches
every drop site (scope exit, closure-capture release, thread-transfer, var
reassign) without the static type, driving per-field retain (on construct /
projection-copy) and release (on drop, nested recursing). `rc` at offset 0 means
the existing `lin_rc_retain`/RC machinery works unchanged. Field read is a
constant-offset load; construction stores fields by offset with no string keys.
Operations that need the universal JSON shape (`==` cross-representation,
`toString`, `keys`, spread, dynamic `obj[k]`, `AnyVal` boundary, thread-transfer)
**materialize** the struct into a boxed `LinObject` at that edge — correct, and
the slow path is only the rare ops, not field access.

Arrays of **all-scalar** sealed records (`T[]`) are stored as a `LinArray` of
**contiguous, header-less, packed element payloads** (new `elem_tag = 0xFE`;
element stride + descriptor in trailing `LinArray` fields, leaving the
flat/tagged element offsets untouched). The array owns its elements, so there is
no per-element refcount; `arr[i].field` is a constant-stride GEP + load.

**Rationale**: Object/record-heavy code paid a `lin_object_get` hash lookup +
boxed-pointer chase + unbox on *every* field access, regardless of how precisely
typed (`crates/lin-codegen/src/codegen/types.rs` previously discarded the known
`Type::Object` shape). A sequence of measured experiments (box pool, Perceus
reuse, box elimination — all in `docs/`/memory) established the cost is the
representation, not the allocator. Sealed layout removes the call, the lookup,
and the box in one move. Measured: **~83×** faster field access on an
access-bound scalar-record loop, **~5.9×** on a mixed String-field record,
**~87×** on a scalar-record array versus a boxed `AnyVal[]`, and **~5.7×** on the
`records` cross-language benchmark versus the same code typed `:AnyVal`.

A `Type::Object` carries a `sealed: bool` (set when a named record type resolves;
`false` for anonymous literals, inferred shapes, and the `Error` alias). The flag
is **representation-only**: the manual `impl PartialEq for Type` ignores it, and
`compat.rs` ignores it, so inference, narrowing, exhaustiveness, and structural
compatibility are exactly as before.

**Rejected / deferred alternatives**:
- **Sealing by shape (any all-scalar object, named or anonymous)** — rejected: it
  would seal pervasive anonymous `{x,y}` literals and force conversions at most
  boundaries. Gating on the *named* `sealed` marker keeps the fast layout where a
  programmer named a precise shape, and keeps anonymous/`AnyVal` flow boxed.
- **Opt-in `sealed`/`exact` keyword** — rejected in favour of "all named record
  types are sealed", which needs no new syntax and matches the intuition that
  naming a type names an exact shape.
- **NaN-boxing / a non-copying reinterpretation of a wider value as a narrower
  layout** — unsound under width subtyping + unordered objects; the non-mutating
  boundary projection is what restores soundness.
- **Stack allocation of non-escaping sealed records (Stage 4)** — *initially*
  rejected: the first prototype kept the lowering owning-model's per-read
  `lin_rc_retain`/`lin_sealed_release` *calls* on the stack value (made no-ops by an
  immortal-RC guard, but the guarded calls across the non-inlinable runtime boundary
  cost more than the cheap heap allocation they replaced — **~12% slower** on
  `records`). **Now SHIPPED** once the stated prerequisite was implemented:
  `lin_ir::escape` is a sound escape analysis (carry-class union-find over
  representation-preserving aliasing edges + self-`TailCall` arg↔param unification;
  fail-safe to heap on any Return / container-store / closure-capture / repr-changing
  coerce / unknown-retaining-call use) that marks each non-escaping all-scalar sealed
  `MakeObject` with `stack = true` AND **deletes every `Retain`/`Release` instruction
  on the proven-stack-resident carry class** (so the no-op RC calls vanish from the IR
  entirely and the entry-block `alloca` SROA-promotes to registers). The immortal-RC
  header sentinel is kept as defense-in-depth. Result: the `records` `@step` hot loop
  went from 25 retain / 25 release / heap-alloc per iteration to **0 / 0 / a reused
  stack alloca**; measured **3532 ms → 583 ms (~6.1×)** on the `records` benchmark
  (median of 11 interleaved runs vs current master), turning the old regression into
  a win that **beats Go** (≈717 ms) and closes toward Rust (≈240 ms). ASan-clean over
  the full `stdlib`+`examples` corpus plus dedicated escaping fixtures (returned /
  array-stored / closure-captured stay heap; high-N TCO loop has no stack growth and
  no use-after-return). Heap-field sealed records remain heap (Stage-4 scope =
  all-scalar only).

**Consequence**: One stdlib type required migration, and it is the canonical
illustration of the one user-visible semantic change. `std/test`'s
`Assertion = { "type": String }` deliberately used a named type as an **open
carrier** — a failing assertion stuffed extra keys (`message`/`expected`/
`actual`) that the reporter reads by name. Under sealed semantics a named-typed
value drops extra fields on the projection copy, so the assertion helpers/matchers
now return `AnyVal` (values keep their extra keys; the array-of-assertions test-body
guard is preserved at the array level). **The idiom that sealed records break:** a
named record type used as a deliberately-extensible bag of extra fields. Code that
needs open extra-field carry-through must type the value `AnyVal`, not a named
record. This is the §5.9.1 lossy-projection rule (see SPECIFICATION). Implemented
across Stages 0.5 (inert `sealed` marker through resolution), 1 (scalar records),
2 (heap-field records), and 3 (scalar-record arrays); arrays of heap-field records
remain boxed (a follow-up). The whole change is ASan-verified (the per-field RC at
every drop site is the UAF/double-free-prone surface) and run-equivalence-checked
over `stdlib/`+`examples/`.

## ADR-058: An evidence-free empty collection literal requires a type annotation

**Status**: Accepted.

**Context**: A context-free empty literal inferred a degenerate element type — `[]` →
`Array(Never)`, `{}` → an empty record `{ }`. This silently misbehaved: the type carried no
usable element information, so it forced array-building primitives (`std/array.push`/`append`/
`prepend`/`compact`) to keep an opaque `(AnyVal, …)` signature, which in turn meant the element
type was never checked — `push(intArr, "a string")` type-checked and would corrupt at runtime.

**Decision**: An empty collection literal (`[]` or `{}`) with **neither contextual type evidence
nor contents** is a compile error that asks for an annotation. "Contextual evidence" is any of: an
annotation on the binding, a typed function parameter (argument position), a declared return type,
or a typed array element. The check is deliberately narrow and surgical: it fires only in the
genuinely contextless position — an un-annotated `val`/`var` binding whose value is a *bare* `[]`
or `{}` (`checker/stmt.rs`, gated on the `expected.is_none()` branch via `empty_literal_kind` in
`checker/helpers.rs`). Every contextual empty still flows through `check_expr` with the expected
type pushed down and is **unaffected** — `val a: Int32[] = []`, `f([])` into a typed param, a
`(): Int32[] => []` return, `val m: { String: Int32 } = {}`, and `val o: {} = {}` for a dynamic
record all keep working exactly as before.

Error messages:
- array: `cannot infer the element type of an empty array literal; add a type annotation, e.g.
  `val xs: Int32[] = []``
- map/object: `cannot infer the value type of an empty map/object literal; add a type annotation,
  e.g. `val m: { String: Int32 } = {}``

**Phase 2 (the array-builder generic payoff) is DEFERRED, not delivered.** With an annotated
accumulator the natural follow-up is `push = <T>(arr: T[], item: T): Null` (and likewise
`append`/`prepend`), which would finally CHECK the element type and close the `push(intArr,
"str")` hole. That generic form does NOT compile correctly today: the monomorphized body
`push$<T>` calls the `lin_push` intrinsic with its `item: T` param, and the intrinsic mishandles a
BOXED element arriving across that param boundary for several element representations —
- a borrowed `AnyVal` element (e.g. `push(acc, m["k"])` over a stream `.for`) **double-frees** (the
  codegen `Array(AnyVal)` path routes to `lin_array_push_tagged`, which CONSUMES the box without an
  inner retain, contradicting the IR's `transfer_into_container` retain-semantics assumption); and
- a concrete heap-object element (e.g. `push(pqEntries, e)` over a `{ … }[]`) is stored as a raw
  object pointer though it is actually a `TaggedVal*` box → an `index_probe` crash on read.

These are pre-existing monomorphized-body/intrinsic representation gaps that the empty-literal
requirement does not remove. Making `push`/`append`/`prepend` generic is gated on first fixing that
representation contract (ASan-verified RC work). `append`/`prepend` carry an additional independent
blocker: a literal item (`b.append(3)` on a `UInt8[]`) defaults to `Int32` and splits the static
`T` from the flat runtime representation (a call-site literal-width inference gap). `compact` keeps
`AnyVal` because its natural `<T>((T | Null)[]): T[]` is still unparseable (postfix `[]` on a
parenthesized union). `arrayAllocate` stays `(Int32): AnyVal` (a return-only `T` would force an
annotation at every call site). So Phase 2 remains future work; `push`/`append`/`prepend` keep
their `(AnyVal, …)` signatures for now.

**Consequence**: The newly-erroring evidence-free empty literals across the repo were annotated
(`stdlib/string.lin`, `stdlib/array.lin`, `stdlib/iter.lin`, `stdlib/object.lin`, plus
`*.test.lin` and several `examples/`/`benchmarks/`/`docs-site/builder/` accumulators). The
`std/test`-style dynamic record accumulator pattern (`var o = {}; o[k] = v`) annotates as `: {}`
(the empty-record type, preserving the growable `LinObject` backing) — NOT `AnyVal`, which has a
pre-existing escaping-object bug, and NOT `{ String: T }`, which switches to the hashed `LinMap`
backing and changes `toString`/`keys` behavior.

**Amendment — an empty literal adopts its generic param's resolved type (e.g. from an annotated
callback parameter).** `nums.reduce({}, (acc: { String: Int32 }, id) => …)` previously failed: the
`{}` was inferred bottom-up as an empty record and bound `reduce`'s `U` to it, so the
`{ String: Int32 }` the callback then established for `U` no longer matched the seed. The rule is
deliberately a *last resort* (`retype_degenerate_empty_literal_args` in `checker/call.rs`): after
ALL other inference for the call — sibling arguments, int-literal defaults, the expected-result
seed (ADR-085), and every callback argument — an empty `{}` / `[]` argument of a GENERIC parameter
whose type disagrees with the settled one (a `[]` whose element type differs — its degenerate
`Array(Never)`, or a width an earlier pass gave it before a callback rebound the type parameter; a
`{}` whose empty-record typing does not fit the param) is re-checked against the parameter's now fully-resolved type. It never retargets or
overrides a binding; it only adopts the type the call already settled on. The target is that type
when it has the literal's shape (`{ K: V }` map for `{}`, array for `[]`), or the single such arm
of a union (the declared union's arms, and a type parameter's resolved union's arms, e.g.
`U = { String: Int32 } | Null`) — when several arms match, the unique arm whose declared form mentions a type
parameter (`a: T[] | String[]` → the `T[]` arm). No unique fully-determined target → the literal is
left as is and the usual diagnostics apply. Consequences: a genuinely incompatible sibling (a
record, or an `AnyVal`, flowing into a param the callback made a map) is now reported as the
sibling's mismatch rather than as "add a type annotation" at the `{}`; and a suffixless integer
literal's `Int32` default still binds `T` before the callback is checked (`f([], 5, (x: Int64) =>
…)` still type-checks: `T` is bound only by the literal's `Int32` default, so the annotated callback
rebinds `T` to `Int64` and the literal (and an `[]` seed) follow it. The iterator-callback "index
parameter must be Int32" check is skipped for such a slot — issue #36. A `T` pinned by a non-literal
argument, e.g. `xs: Int32[]`, is NOT rebound and is still rejected). Side effect: an `[]` seed whose
accumulator is a flat scalar array (`reduce([], (acc: Int64[], x) => …)`, `map([], (x: Int64) =>
…)`) previously type-checked with an `Array(Never)` seed whose representation disagreed with the
flat `Int64[]` the callee uses (wrong element reads / codegen panics); it is now typed `Int64[]`.

This replaced an earlier design that harvested lambda-annotation bindings into a separate hint map
and directed the literal *before* sibling inference; that required an accumulating set of special
cases (sibling precedence, union-arm retargeting, conflicting annotations, solved-var pollution) and
was dropped in favour of the single "adopt the settled type" rule above.

## ADR-059: Generic `push`/`append`/`prepend` (`<T>(arr: T[], item: T)`) — Phase 2 delivered

**Status**: Accepted. (Delivers Phase 2 deferred by ADR-058; depends on ADR-058's empty-literal
annotation requirement.)

**Context**: ADR-058 deferred making `push`/`append`/`prepend` generic because the generic body
exposed codegen/RC gaps. On current master several relevant fixes had landed (null-complement
narrowing, empty-array-arg flat-scalar element adoption, is-pattern TypeVar substitution in
monomorphization). Re-establishing the gaps on master under AddressSanitizer found that the two RC
gaps ADR-058 named (borrowed-`AnyVal` double-free; concrete-object `index_probe` crash) **no longer
reproduce** — the borrowed-`AnyVal` push is RC-balanced, and the concrete-object push reads back
correctly — and the `append(UInt8[], 3)` literal-width gap is closed at the *empty-array-arg* level.
But making the signatures generic surfaced four NEW representation gaps, now fixed:

1. **Literal-width clobber across args** (`append(uint8Arr, 221)` → `Int32[]`): the bare integer
   literal's `Int32` default overwrote the `T = UInt8` binding the array arg established. Fixed in
   `lin-check` (`checker/call.rs`): a bare `IntLit` item DEFERS its substitution and only binds an
   otherwise-unbound `T`; the canonical binding is taken from the first (container) arg, and a later
   compatible arg never clobbers it (`collect_and_save_subs_no_clobber`). Applied to both
   `infer_call` and `infer_dot_call`.
2. **Concrete-object element corruption** (`push(out: Field[], {…})` crashed at `object.rs:195` /
   misaligned scalar deref): the element was projected into a SEALED struct but stored raw into the
   TAGGED array under `TAG_OBJECT`. Fixed in `lin-codegen` (`codegen/data.rs`,
   `tagged_array_push_value`): a sealed-repr Object element is MATERIALIZED to a boxed `LinObject`
   before the tagged store. The matching RC: the source sealed struct STAYS OWNED (the
   materialization retains its heap fields; scope-exit's `lin_sealed_release` balances them), so
   the IR's per-element transfer-retain is skipped for this case (`lin-ir` `lower.rs`,
   `push_sealed_elem_into_tagged`, mirroring `push_into_sealed_array`).
3. **Nested generic push in a cross-module generic** (`mymap<T,U>`'s `push(result: U[], …)`
   monomorphized to `mymap$Int32_Int32` heap-buffer-overflowed): the re-homed `push` (an
   import-of-import thin intrinsic wrapper) was re-homed to the boxed `std_array_push` `$AnyVal`
   specialization instead of inlined to the `lin_push` intrinsic. Fixed in `lin-ir`
   (`monomorphize.rs`, `classify_origin_slot`'s `Import` arm): an import-of-import whose source
   defines a thin intrinsic wrapper is INLINED to the intrinsic, so `lin_push`'s runtime
   element-tag dispatch keeps the flat representation.
4. **Dynamic (`AnyVal`) element into a concrete-scalar array** (`push(buf: UInt8[], src[i]: AnyVal)` →
   `zext ptr` codegen error): a genuinely-`AnyVal` (or leftover inference-var) item flowing into a
   bare-`TypeVar` param a container arg pinned to a concrete type is REBOUND to the `AnyVal` wildcard,
   so the call monomorphizes at `$AnyVal` (→ `lin_push_dyn`, which converts the boxed element into the
   array's runtime slot — the non-generic `push` behaviour). Fixed in both `lin-check`
   (`infer_call`/`infer_dot_call`) and `lin-ir` (`monomorphize.rs`), since the monomorphizer
   re-derives subs independently.

**Decision**: `push = <T>(arr: T[], item: T): Null`, `append`/`prepend` = `<T>(arr: T[], item: T):
T[]`. The element type is now CHECKED — `push(intArr, "str")` / `append(intArr, "s")` are compile
errors, closing the soundness hole. `compact` stays `(AnyVal): AnyVal` (its natural
`<T>((T | Null)[]): T[]` is still unparseable — postfix `[]` on a parenthesized union). The
empty-literal annotation requirement (ADR-058) is a HARD PREREQUISITE: without it an unannotated
`val acc = []` is `Never[]` and generic push mis-stores elements as `null`; with it the accumulator
pins `T`. This branch therefore carries ADR-058's checker change and annotations (cherry-picked) and
**must land at or after Phase 1**.

**Verification**: RC balance verified under AddressSanitizer (runtime built with
`-Zsanitizer=address`, linked via clang `-fsanitize=address`). The borrowed-`AnyVal`, closure-`AnyVal`,
concrete-object, and cross-module-generic push churn loops (5000 iters) are clean of
use-after-free / double-free / heap-overflow. A pre-existing, change-independent leak in the
sealed-record-array push path remains on master (same magnitude with the old `AnyVal` `push`); it is
out of scope here.

**Consequence**: No repo-wide call-site sweep was needed beyond ADR-058's annotations — the four
fixes make every existing `push`/`append`/`prepend` call site (incl. `examples/codec`,
`examples/raspberry-controller`, the `decode`/`appendBytes` `AnyVal`-element patterns, and the
cross-module `mymap`) compile and run correctly. Regression tests in
`crates/lin/tests/integration.rs` and `stdlib/array.test.lin`.

## ADR-060: Enforce `lin_*` intrinsics are stdlib-only

**Status**: Accepted. (Enforces the long-standing rule from ADR-002/ADR-008.)

**Context**: Compiler builtins use `lin_*` names (`lin_print`, `lin_object_set`, `lin_array_allocate`,
`lin_map`, …). Per ADR-002/ADR-008 and CLAUDE.md these are *stdlib-internal only* — user code must
use the clean stdlib re-exports (`print` from `std/io`, `arrayAllocate` from `std/array`,
index-assignment `obj[k] = v` instead of `lin_object_set`). The rule was documented but **not
enforced**: `register_intrinsics()` defines all 72 `lin_*` intrinsics into *every* module's type env,
so user code could call them directly (`examples/dijkstra` was found doing exactly this).

**Decision**: Gate intrinsic name resolution on a per-module `Checker.allow_intrinsics: bool`. The
flag is the OR of two things, set by the compile pipeline: `is_stdlib` (the trusted-stdlib signal
already threaded per module, the same source as `lenient_json`) and the `LIN_ALLOW_INTRINSICS`
test-only escape-hatch env var. A dedicated flag rather than reusing `lenient_json` keeps the two
meanings distinct (`lenient_json` is specifically about AnyVal→concrete coercion).

**Choke point**: every bare-name reference — call targets `lin_foo(...)` (via `infer_call` →
`infer_expr`) and intrinsic-as-value uses — flows through `Checker::infer_ident`. After the binding
resolves to a `slot`, if `!allow_intrinsics` and `self.intrinsic_slots.contains_key(&slot)`, emit a
hard error ("`<name>` is a compiler-internal intrinsic and cannot be used in user code") with a help
pointing at the stdlib equivalent. The check sits before capture-tracking / stream-affine logic.

**Escape hatch**: `LIN_ALLOW_INTRINSICS` re-enables intrinsics for the compiler's own
monomorphization/codegen fixtures, which legitimately drive `lin_*` directly from user-level `.lin`
sources (e.g. the IR-proof tests asserting flat-array allocation, the object-grow tests). The
integration-test helpers (`run`, `run_expect_err`, `check_source`, `lin_check_ok*`, and the inline
IR-proof `Command`s) set it via the shared `lin_cmd()` builder; the negative regression test
(`test_intrinsic_rejected_in_user_code`) uses a bare `Command` *without* it.

**Unaffected**: ffi-declared `lin_*` foreign symbols in the stdlib (`lin_signal_wait`,
`lin_io_read_line`, `lin_string_trim`, …) are NOT in `intrinsic_slots` — they are declared via
`import foreign "lin-runtime"` — so gating on `intrinsic_slots` membership leaves them alone. Stdlib
modules check with `allow_intrinsics = true`, so their own intrinsic re-exports keep working.

## ADR-061: Record intersection types (`&`)

**Status**: Accepted.

**Context**: Lin had union (`|`) but no way to say "this record plus these extra fields". The
language author wanted `type OldPerson = Person & { "wisdom": Boolean }` to produce the record with
all of `Person`'s fields plus `wisdom`, without re-typing the base.

**Decision**: Add a **record-only** intersection operator `&` at the type level. `A & B` resolves to
a plain `Type::Object` whose fields are the UNION of both operands' fields. There is NO new runtime
or codegen representation — the result is an ordinary record type, so sealed-records (ADR-057) and
all width-subtyping machinery apply to it unchanged.

- **Grammar/precedence**: `&` binds tighter than `|` (TypeScript convention), so `A & B | C` parses
  as `(A & B) | C`. It is left-associative; `A & B & C` merges all three. Implemented as a new
  parser level `parse_type_intersection` sitting between `parse_type_expr` (`|`) and
  `parse_type_primary` (the leaves), in `crates/lin-parse/src/parser/types.rs`. New AST node
  `TypeExpr::Intersection(Vec<TypeExpr>, Span)` (`crates/lin-parse/src/ast.rs`). A single operand
  passes straight through, so non-intersection types are unaffected.
- **Resolution** (`crates/lin-check/src/resolve.rs`): resolve each operand; each must be a
  `Type::Object` or it is an error. Merge the field IndexMaps left-to-right; a key seen twice must
  have the SAME field type (de-dup) or it is an error.
- **Field conflict** (same key, different types) → `intersection type has conflicting field "k": T1 vs T2`.
- **Non-record operand** → `intersection \`&\` is only valid between record types; operand \`T\` is not a record`.
- **`sealed` flag**: the merged object is produced UNSEALED, exactly like an inline object-literal
  annotation. When the intersection is the body of `type T = A & B`, the named-annotation path
  (`expand_named_body`) seals the unfolded `Type::Object`, so **named = sealed** is inherited
  automatically — no special-casing needed.

**Consequences**: No codegen/IR change — the result is a `Type::Object` like any other (verified:
`cargo build --workspace` is clean, no exhaustiveness arm needed in codegen/IR, which never matched
on `TypeExpr` directly). The formatter gained an `Intersection` arm (`A & B`) so `&` round-trips.
Restriction is documented: intersection is record-only in this first cut (no field-type
intersection, no `&` with unions/scalars). A richer "intersect the field types" semantics is left
for later; the clean sound rule for records is "fields must agree or error".

## ADR-062: Representation-inference pass (packed-vs-boxed dataflow) — *superseded*

> **Superseded by ADR-069 (the representation reset).** This made a record's
> representation a flow-sensitive dataflow fact (a packed-vs-boxed lattice with a
> `verify()` pass, a boxed shadow, and `BoxKeepPacked` opcodes) — the origin of the
> "path-9" dead ends. ADR-069 makes representation **type-determined** (a record is
> *always* a flat packed struct; the dynamic case is the runtime-tagged
> `TAG_RECORD`/`AnyVal`), deletes the flow inference and the boxed shadow, and
> collapses `repr.rs` to a pure layout calculator. See ADR-069 and
> `PERFORMANCE.md` §5.6.

## ADR-063: Stage 3b — whole-program record-representation consistency — *abandoned*

> **Abandoned (closed-negative), folded into ADR-069.** The premise — that packing
> heap-field record graphs end-to-end would move RAPTOR's query phase toward
> Go/Node — was built, measured, and shown false (digest-correct typed RAPTOR ran
> ~1.8–3.5× *slower*; the dominant cost is representation-boundary materialisation,
> not the field read this set out to make constant-offset). Never shipped as its own
> direction; the surviving packed-record machinery lives under the unified model of
> **ADR-069**.

## ADR-064: Unboxed tagged sum types (`SumNode`) + keep-packed-through-containers via a runtime tag

**Status**: Accepted (Stages 0–4 implemented + measured; merged to master). Stage 5 (arena/FBIP node
reuse) deferred as low-value for this workload.

**Problem.** A recursive tagged union typed as `AnyVal` (the interpreter/parser/compiler workload class —
`type Ast = Num | BinOp`) compiles to boxed string-keyed `LinObject`s reached by non-inlined
`lin_object_get` per field, with `lin_matches_schema` dispatch. Measured ~77× Rust on the `interp`
benchmark. Neither sealed records (monomorphic, one field-map) nor the shipped union-discrimination
(still boxed) close it, because the value is intrinsically a *union* AND *recursive*. The only
representation that does is an unboxed tagged sum type — an inline discriminant + max-variant packed
payload, recursive children by `*SumNode` pointer, O(1) tag-switch dispatch, const-offset fields.

**Decision.** A union of ≥2 sealed records sharing a distinct `StrLit` discriminant, every other field a
scalar or a recursive self-reference, packs as a heap `SumNode` `[u32 rc | u32 size | u64 desc | u32 tag
| u32 pad | payload]` (mirrors the sealed-record header so `lin_rc_retain` works verbatim). It is another
`Repr::Packed(Layout::SumNode)` in the ADR-062 pass — same single-owner dataflow, same
materialize-at-dynamic-edges discipline. Self-recursion is detected env-free (the unique `Named` in the
variant fields). Recursive children are `KIND_SUMNODE` owned pointer slots with a recursive RC drop walk.

**The hard part — keep-packed through boxed containers, and how the store/read asymmetry was solved.**
For a `SumNode` to stay unboxed inside a boxed record field or `{String:_}` map value (essential: the
`interp` parser cursor `{node, pos}` else round-trips boxed↔packed every parse step and the unboxed-eval
win is *swamped* — measured 0.768 s, a regression vs the 0.526 s `AnyVal` baseline), the store and the read
must agree on representation. They CAN'T agree statically: the store sees the value's sum-union type, the
read sees the field's declared type which the checker leaves as a partially-expanded `Named`/`Union`. The
resolution is a **distinct runtime tag `TAG_SUMNODE`** that makes the slot self-describing — the read
dispatches on the tag (`TAG_SUMNODE` → unwrap the still-packed `*SumNode` zero-copy + retain; `TAG_OBJECT`
→ project), so no static agreement is needed and the general repr STEP-4 coercion pass was NOT required.
The tag also routes the slot's RC to `lin_sumnode_release_self` (never `lin_object_release`, which would
misread the SumNode's offset-4 size as a `LinObject` length — the type-confusion class). The
genuinely-dynamic consumers (`toString`/`==`/json/spread/worker-transfer) MATERIALIZE to a real
`LinObject` via a per-type materializer fn-ptr stored at the `SumDesc` head, so a kept-packed pointer
never escapes its representation domain (a cross-thread one would be a UAF). **Result: `interp` 0.437 s,
1.20× faster than the `AnyVal` baseline and 1.76× faster than the materializing port; `evalNode` fully
unboxed.** With the AST unboxed the next floor is tokenizer strings / `Token[]` alloc / closure ABI, not
the AST — so Stage 5 (FBIP node reuse) is deferred as low-value until profiling says node alloc/RC
dominates.

**Soundness.** Every stage is ASan-gated (the recurring RC/UAF class; `cargo test` does not catch it).
The repr `oracle_check`/`verify` debug-asserts gained `SumNode` arms making a packed/boxed mismatch a
debug-build compile panic. Two classes of bug were found ONLY by behavioral + ASan testing of the
canonical *build-in-a-function-and-return* and *store-in-a-container-and-read-back* shapes (NOT by
`cargo test`, and NOT by the agents' inline-construct tests): a tail-return nested-child pushdown gap, an
untyped-object store CloneBox-on-raw-SumNode overflow, and a map-round-trip double-release (four arg
classifiers each claiming the one projected node). **Lesson: for representation changes, ASan-green ≠
correct — a wrong-repr read is often an ASan-invisible logic error; verify the real workload shape
behaviorally.**

## ADR-065: Ownership as an IR fact, one combinator loop emitter, push-model flatMap fusion, and lambda-set devirtualization

**Status**: Accepted (landed incrementally on master, 2026-06-11; the ownership-fact migration is
ongoing — 3 of ~14 per-site heuristics consumed, the rest staged behind the same verifier).

**Context**: A four-subsystem coherence audit found one recurring failure mode across the IR/codegen
boundary: **the same fact was decided in N independent places that had to be kept byte-for-byte in
lockstep, with any drift an ASan-only-catchable UAF.** Three instances drove this ADR's structural work,
plus one perf opportunity the audit surfaced:
- **Refcount ownership** was re-derived ad hoc at every site that retains/releases (`own_for_read`,
  `own_for_store`, the Index-result lifetime, the borrowed-container-base gate, the intrinsic
  retain/release table). No single source said what a function/intrinsic does to its arguments'
  ownership, so each site guessed and the guesses could disagree (the leg1 leak class).
- **The counted-loop scaffold** was hand-copied across six combinator emitters (`for`/`map`/`filter`/
  the fusion engine/`emit_index_loop`/`emit_packed_index_loop`) and again in `lower_while` — ~95%
  identical CFG with subtly different early-exit/phi-back-edge handling (`calls.md §3`).
- **flatMap** was treated as a fusion *barrier* (it splits a chain), forcing a materialized intermediate
  array where the rest of the chain fused to a zero-allocation loop.
- **The non-devirtualizable call boundary** (ADR-044, `docs/PERFORMANCE.md` §4): a combinator calling
  its callback through the uniform boxed-closure ABI boxes each element and unboxes the result across an
  opaque indirect call. The path-8 finding said named-call devirt is a dead end (named calls are already
  direct); the real lever is *lambda-set*-shaped — the callback site *inside* a stdlib combinator body.

**Decision**: Replace each "decided in N places" pattern with a single authority, and take the one
devirtualization the profile justified.

1. **Ownership is a first-class IR fact, verified, then consumed.** `LinFunction` carries
   `param_conventions: Vec<Convention>` and a `ret_convention`, where `Convention ::= Borrow | Own |
   Inout`, inferred during lowering and seeded from a hand-audited intrinsic ownership table
   (`crates/lin-ir/src/ownership_verify.rs`). A report-only `LIN_OWNERSHIP_SHADOW` pass walks every
   call edge and checks RC balance against the declared conventions — it ships **inert** (zero behaviour
   change) and is the standing oracle. Per-site RC heuristics are then **migrated to read the fact**
   instead of re-deriving it: consumed so far are the **Index-result lifetime** (`609a4f10` →
   `index_result_convention`), the **owning-read / owning-store strategy** trichotomy (`ea7e59dc` →
   `owning_strategy`, the single authority `own_for_read`/`own_for_store` mirror), and the
   **borrowed-container-base gate** (`9dcd8945`). Each migration is proven byte-identical (sorted-IR
   diff = 0, ASan A/B identical, RAPTOR digest exact). The remaining ~11 sites (notably `tco_owns` —
   not byte-identical — and the full intrinsic table, taken last) are staged behind the same verifier.
2. **One combinator loop emitter.** `emit_combinator_loop` (`lin-ir/src/lower.rs`) is the single
   counted-loop scaffold, parameterized by element access (`Materialize` vs `Packed` view) and a
   `LoopFlow` return (`Fallthrough` vs `ContinueIf` for early-exit), with a dedicated latch block so the
   header phi back-edge is always latch-relative (no `patch_phi_incoming`). `emit_index_loop` /
   `emit_packed_index_loop` become thin wrappers, and `lower_while` is re-expressed through it. Output
   is byte-identical on the run-equivalence corpus for `for`/`map`/`filter`/fusion/`while`.
3. **flatMap fuses as a push-model loop-nest stage**, not a barrier. `FuseStage::FlatMap` lowers a
   flatMap-bearing chain via a recursive CPS engine (`fm_process`/`emit_flatmap_fused_loop`) that wraps
   the downstream pipeline in an inner loop over each `f(elem, idx)` inner array; flatMap-free chains
   keep the original linear lowering byte-identically. Output-position indices thread via per-stage
   counter cells; the inner array is released after its inner loop and inner elements reclaim through the
   existing `free_combinator_*` discipline. A barrier mid-chain *splits* the chain — it does not kill
   fusion. Empty-inner (`x => []`), lone, string-inner, and barrier-split cases are all covered.
4. **Lambda-set devirtualization for `find`/`some`/`every` with a named no-capture callback.** The
   monomorphizer gains a per-callback specialization axis: a call to `find`/`some`/`every` with a bare
   reference to a top-level no-capture function `L` mints a specialization keyed on `(type args,
   callback identity)`, then **substitutes the callback parameter with `L`** inside the combinator body,
   turning the per-element boxed indirect call into a direct `@L(i32)` call. A capturing lambda or a
   stored/passed `Function` value correctly stays on the indirect path. This is the realized, narrow
   form of the lambda-set thesis (the path-11 direction); the general whole-surface case is unsolved.

**Consequences**:
- **Coherence**: ownership, the loop scaffold, and the fusion stage each now have one authority. Future
  RC work edits the convention table / `ownership_verify`, not N call sites; future loop work edits
  `emit_combinator_loop`, not seven copies. The `LIN_OWNERSHIP_SHADOW` verifier makes a convention
  drift a reported violation rather than a silent UAF.
- **Perf** (all measured; see `docs/PERFORMANCE.md` §5): Wave C devirt measured **2.54×** on a
  `find`+`some` microbench (2 M `Int32[]`, 200 iters: 32.6 s→12.85 s), RAPTOR IR byte-identical (it has
  no inline-named-callback `find`/`some`/`every` site). The capturing-lambda inline re-land (ADR-044
  update) measured **~3.9×** on a local-capture map/reduce microbench. The loop-emitter unification and
  the ownership migrations are **not** perf wins themselves — they are byte-identical refactors that buy
  coherence; flatMap fusion removes the materialized intermediate where the rest of the chain already
  fused.
- **Soundness / verification discipline**: every ownership migration and the loop unification are gated
  on **byte-identical IR** (sorted-IR diff = 0) plus ASan A/B and the RAPTOR digest, not just a green
  `cargo test` — consistent with the repr-work lesson that ASan-green ≠ correct for representation/RC
  changes (ADR-062/064). The capturing-lambda inline's earlier revert (a per-iteration loop-body
  `alloca` → stack overflow at scale, invisible to the single-cell harness) is why the re-land hoists
  the scratch alloca to the entry block and is verified on a 100 k-element scaling fixture.
- **Staging**: the ownership-fact migration is deliberately incremental — the fact ships inert first,
  each consumer is a separate byte-identical step, and the not-byte-identical consumers (`tco_owns`) and
  the broad intrinsic table are sequenced last so the high-confidence wins land without waiting on the
  hard cases.

## ADR-066: Null-coalescing operator `??`

**Status**: Accepted (implemented; lexer/parser/checker/formatter, lowering by desugar).

**Decision.** Add a built-in binary operator `a ?? b` with the semantics `if a != null then a else b`:
`a` is evaluated exactly once, and `b` only when `a` is `Null` (short-circuit). It is the lowest
binary rung (rung 13, below `||`; SPECIFICATION.md §8.2/§8.3), left-associative, so `x ?? y ?? z`
chains and `a ?? b == c` parses as `a ?? (b == c)`.

**Why an operator, not a stdlib `or(a, b)`.** Operators in Lin are built-ins, not functions (§8.1) —
a function form cannot short-circuit (both args are evaluated before the call), and the defaulted-read
idiom is pervasive enough (`m[k] ?? default`, `cfg["timeout"] ?? 30`) to earn surface syntax. The
keyed convenience `object.get(m, k, default)` already existed and stays; `??` generalises it to any
nullable expression and is what `get` is now documented in terms of.

**Coalesces `Null` only — never `Error`.** Lin's value-based error convention (§4, §20) requires
failures to stay explicit. If the left is `T | Null | Error` and holds an `Error`, that `Error` flows
**through** `??` unchanged — it is NOT replaced by the default (which would silently swallow real
failures). The result type is `(T | Error) | D`. This is the single most important semantic choice and
is regression-tested (`test_coalesce_error_passes_through`).

**Never-null left is a compile error.** The left type must be able to be `Null` (bare `Null`, a union
containing `Null`, or `AnyVal`). A left that is never null (`5 ?? 1`) makes the default dead code, so it
is a spanned diagnostic rather than silently accepted. The result type strips `Null` from the left and
unions the right's type `D`, collapsing to the bare stripped type when `D` is assignable to it —
identical to `if x != null then x else d` and to `object.get`'s documented collapse (reuses the
existing `without_null`/`flatten_union`/`types_compatible` helpers, no new typing machinery).

**JS-style no-unparenthesised-mixing rule.** `a || b ?? c` and `a ?? b || c` are parse errors telling
the user to parenthesise. This avoids the genuinely-ambiguous reading and matches JavaScript/TypeScript
(and Swift/C#'s spirit). It is the conservative choice: the restriction can be *relaxed* later (pick a
precedence and allow the mix) without breaking any program that compiled under it; the reverse — adding
a restriction later — would be a breaking change. Detected in the parser at the `??` rung via a
transient "did this operand consume a top-level `&&`/`||`?" flag that nested parenthesised groups reset.

**Lowering: desugar, do not hand-roll RC.** `??` is NOT desugared in the parser (a dedicated
`Expr::Coalesce` AST node keeps the formatter able to round-trip `??` exactly as written, parens and
all). It is desugared in the **checker** to `{ val tmp = left; if tmp != null then tmp else right }`
over a fresh anonymous slot, producing ordinary `TypedExpr::Block`/`If`/`LocalGet`/`BinaryOp(NotEq)`
nodes. This inherits the proven `if`/`else` + `!= null`-narrowing lowering, ownership, and
RC-reconciliation paths verbatim — instead of writing new retain/release logic over a union temp, which
is historically the #1 source of leaks/UAF in this codebase. Codegen needed **zero** changes.

**Continuation lines.** A line beginning with `??` is a continuation of the previous logical line
(suppressed INDENT/DEDENT in the lexer, exactly like the existing `&&`/`||` rule — ADR-005), so a long
chain can wrap.

**Non-goals.** No optional-chaining `?.` (Lin's safe-bracket access already null-propagates through
chains — §6.1 — making `?.` redundant); no `??=` compound assignment (low value, and `var` reassignment
covers it); no bare `?` token (a lone `?` stays an unknown-character lex error as today).

## ADR-067: Heap-field discriminated SumNodes; and the `T | Null` repr frontier

**Status**: Accepted/partial (heap-field SumNodes landed 2026-06-12; `T | Null` packing is an
identified, scoped frontier — see below). Extends ADR-064.

**Context**: ADR-064 introduced the `SumNode` repr — a discriminated union of records (≥2 `Object`
variants sharing a `StrLit` discriminant) compiled as a **tagged, packed** value with const-offset
field reads, where the runtime's ~17 dynamic consumers (`toString`/`eq`/`toJson`/`keys`/release/…)
dispatch on `TAG_SUMNODE`. The gate originally admitted only **scalar/Bool** non-discriminant fields:
a variant carrying a `String`/`Array`/nested-sealed field fell back to the boxed `LinObject` path,
where every match-narrow field read costs a `lin_object_get` key-lookup **plus** a `sealed_alloc`
re-materialization. This is the same boxed/AnyVal decay the PERFORMANCE.md §2 RAPTOR penalty traces to:
a typed record that *looks* like JSON should not be *represented* as JSON.

**Decision (landed)**: Widen the SumNode gate to admit **heap-field** variants. A discriminated union
whose variants carry `String`/`Array`/nested-sealed fields now uses the packed SumNode repr; the
runtime already supported heap-field SumNodes (per-variant heap-field drop table in `sumnode.rs`), so
the change was codegen-side: the gate mirror (`repr.rs` + `codegen/types.rs`, which **must** agree or
repr/codegen disagree → miscompile), heap-field slot sizing, the SumDesc drop table, `sumnode_construct`
retain, the materializer's boxing at dynamic boundaries, and the match-narrow direct-read. Measured: a
2-variant heap union's match-narrow reads go from 20 `lin_object_get` + `sealed_alloc` to **0** —
replaced by const-offset GEP loads — with the digest unchanged, ASan-clean RC balance, and byte-identical
output for existing scalar SumNodes. Two non-obvious traps were found and fixed: (1) `has`-pattern
matches must materialize a SumNode scrutinee (its tag is `TAG_SUMNODE`, not `TAG_OBJECT`); (2) a closure
whose declared return type is SumNode-eligible returns a boxed `TaggedVal*`, so the indirect-call result
must be coerced back via `sumnode_project_from_boxed` rather than treated as a raw SumNode (else a
`CloneBox` reads the tag byte as a refcount → silent corruption).

**The `T | Null` frontier (NOT yet landed — documented to prevent re-treading the dead end)**: RAPTOR's
dominant residual cost is `Trip | Null` — a **single** sealed-record variant plus `Null`, which is not a
discriminated SumNode (no second record variant, no `StrLit` discriminant). A `NullableSealed` repr that
made `T | Null` a **raw packed pointer** (null = `Null`, non-null = `*T`) was built and *measurably
works* for the hot path (RAPTOR `scanRouteAt` `lin_object_get` 62 → 0, `scanBack` 13 → 0, digest exact,
RAPTOR ASan-clean) — but it is **unsound**: a raw, *untagged* pointer that escapes to a dynamic consumer
(`toString`/`eq`/…) is misread as a boxed value, producing intermittent heap corruption (the test suite
went from a reliable 72/72 to an intermittent 71/72 with a random victim). Enumerating escape sites to
materialise at each (map-store, then `toString`, then …) is a fix-for-a-fix chain that never closes. The
**sound** direction, consistent with ADR-064, is to give `T | Null` a **distinct tag** (a nullable
SumNode: tag distinguishes `Null` from the packed `T`) so it is self-describing and the existing dynamic
consumers dispatch on it correctly — soundness by construction, no escape analysis. The tag check adds a
small per-read cost over the raw pointer, but eliminates the corruption. This is the recommended path to
round off the typed-RAPTOR cliff; the raw-pointer approach is retired as CLOSED-NEGATIVE-UNSOUND.

## ADR-068: Generation-stamped `TarEntry` opaque handles for composable tar streaming

**Status**: Accepted (implemented; runtime + checker + IR + codegen + stdlib).

**Context.** The existing `untar(s, callback)` terminal and `manifest`/`files` adapters do not compose
with `std/iter`. A user wanting to `filter` archive entries before extracting must write a manual state
machine inside the `untar` callback. The Go `tar.Reader` / Rust `tar::Entries` precedent shows that
composable entry handles are both practical and idiomatic.

**Decision.** Add three exports to `std/archive`:
- `entries(s: Stream<UInt8[]>): Stream<TarEntry>` — splits the byte stream into entry handles.
- `header(e: TarEntry): TarHeader` — always-valid metadata accessor (no lock needed; fields are copied at parse time).
- `body(e: TarEntry): Stream<UInt8[]>` — one-shot body stream; failures (expired / double-taken) are in-band on first read.

**`TarEntry` design axioms:**
1. **Refcounted, not affine.** Unlike `Stream`, a `TarEntry` is refcounted and can be stored in
   variables or arrays. It is NOT single-use — holding a reference past the stream step is the
   basis of the `find`-style early-stop pattern.
2. **Generation counter.** A shared `TarEntriesState` holds a `u64` generation. Each entry is
   stamped at mint time; advancing the archive bumps the generation. `TarBodySource` re-checks
   on every read; a mismatch → in-band Error.
3. **Body is one-shot.** An `AtomicBool body_taken` flag prevents calling `body()` twice on
   the same entry. The second call returns a stream that yields Error on the first read.
4. **Header survives expiry.** Name, size, and typeflag are copied into `TarEntryBox` at parse
   time. `lin_tar_header` reads from the copy — never from the shared state — so it is
   lock-free and valid even after the body expires.
5. **Parent closed when shared state drops.** `TarEntriesState::drop` closes the parent upstream.
   The entries `StreamBox` holds an `Arc` clone; each live `TarEntry` holds another. The
   parent closes when the last `Arc` drops — which is the last `TarEntry` handle going out of
   scope, not when the entries stream closes. This enables the find-style pattern:
   closing the entries stream early keeps the current entry's body alive until the handle is dropped.
6. **Non-transferable.** `TarEntry` is listed in `is_definitely_non_transferable` in
   `lin-check/src/checker/helpers.rs`. An async thunk that returns a `TarEntry` is a
   compile-time error. Cross-thread capture enforcement is at the checker's return-type gate
   (same as `Stream`); a future capture-type check could tighten this.

**`lin_tar_header` calling convention.** The stdlib wrapper `header(e: TarEntry): TarHeader`
generates code that calls `lin_object_get` directly on the return value of `lin_tar_header` (the
codegen treats the return as an unboxed `LinObject*`). `lin_tar_header` therefore returns a raw
`LinObject*` (NOT a `TaggedVal*` from `alloc_tagged`). The wrapper then projects fields from that
object into a sealed `TarHeader` record. This differs from stream item objects, which ARE
returned as `TaggedVal*` via `alloc_tagged(TAG_OBJECT, ...)` and go through `lin_unbox_ptr`
in the `pull_tagged` path.

**`body().promise()` semantics.** A body sub-stream MAY be moved to a worker via `.promise()`;
the compiler does not refuse it (body returns a `Stream<UInt8[]>`, and streams are legally
CAP_MOVE'd). Cross-thread reads are mutex-serialized against the shared cursor state and will
almost always observe generation mismatch — the archive will have advanced before the worker
thread reads — yielding an in-band Error on the first read. This is memory-safe: all cursor state
is behind `Arc<Mutex>` and TarEntry refcounts are atomic. A dedicated non-transferable refusal
for body sub-streams was considered and deferred; the current guidance is to drain the body on
the calling thread (documented in the `body` stdlib doc comment).

**Rejected alternatives.**
- **Lent (affine) body streams.** Making `body()` return an affine `Stream` that the type checker
  bounds to the entry's scope would catch misuse at compile time, but requires an "owned-lifetime"
  type system feature Lin does not have. The in-band Error on first read is pragmatic and explicit.
- **Temp-file spilling.** Buffering the body to a temp file makes the body freely readable after
  expiry but adds latency, disk I/O, and complexity. The use cases that need full body replay are
  better served by `files()` (which already buffers to `UInt8[]`).
- **Making `TarEntry` generic.** A `TarEntry<T>` that carries the parsed body as a `T` would
  require the parser to be a user-supplied function, turning `entries` into a combinator. This
  is a viable design for a typed CSV reader but wrong for a raw tar adapter where body parsing
  is always the caller's responsibility.

## ADR-069: The representation reset — records are flat packed value structs; representation is type-determined (supersedes ADR-062)

**Status**: Accepted (landed incrementally on `master` over the 2026-06-12…14 reset; Stages 0–4 + 6a +
the Stage-6b `Json`→`AnyVal` rename + the genuine-dynamic-object → `LinMap` conversion are merged).
Full as-built status, the staged design, and the honest re-measure are distilled in
`docs/PERFORMANCE.md` §5.6 (the representation reset — path-9 resolution). Supersedes **ADR-062** and
folds in **ADR-063/064/067** (SumNode, the `T|Null` repr frontier) as the now-unified representation
model.

**Context.** ADR-062 made a record's representation a *flow-sensitive dataflow fact* (packed where
provably safe, boxed `LinObject` otherwise), reconciled occurrence-by-occurrence by a `repr.rs`
inference + `verify()` lattice with a "boxed shadow" join. Every hard seam (record unions, map-value
packing, cross-module worker transfer) was a packed-vs-boxed reconciliation, and each fix spawned
another — the "path-9" dead ends. The cost it was clawing back was real (field access on a record was a
string-keyed `lin_object_get`, an LLVM optimisation barrier) but the mechanism never converged.

**Decision.** Representation is **type-determined, not inferred**:

1. **A record is always a flat packed sealed struct** (ADR-057 layout: header then inline scalar fields
   + 8-byte owned pointer slots for heap fields). Field access is **always** a constant-offset load.
   There is no boxed shadow and no flow-sensitive packed-vs-boxed choice. `repr.rs` is a pure layout
   calculator. Records keep **reference semantics** (`val b = a` shares the pointer; mutation through a
   parameter is visible) — so Perceus/`rc_elide` is a pure optimization, never a correctness obligation.
2. **The dynamic case is runtime-tagged, not a compile-time repr.** When a record flows into a slot whose
   static type is dynamic (`AnyVal`) or a union, it is wrapped as **`TAG_RECORD`** — a tagged sealed
   pointer (modelled on `SumNode`, ADR-064) — and dispatched on the runtime tag. No materialization to a
   string-keyed object on the boundary. `match … is T` narrows a union value to the **typed sealed
   pointer**, so member reads stay constant-offset.
3. **Unions of records have a physical repr.** `T | Null` over a sealed record is `Layout::NullableRecord`
   (a nullable sealed pointer — no tag word, null is the discriminant); `A | B` record unions are a
   synthesized tag + sealed payload pointer. This dissolved the union-materialization cost that three
   prior boxed-shadow attempts could not (it required deleting the shadow *first*).
4. **`Json` is renamed `AnyVal`** — the JSON-shaped dynamic top type. It deliberately **cannot smuggle a
   handle**: `Stream`/`Promise`/`Shared`/`TarEntry` are rejected from widening into it (compat guards);
   code that must carry an opaque/parametric value uses generics `<T>` (a non-wildcard TypeVar *does*
   carry handles) or a union for a closed set. `Json` is retained as a deprecated resolver alias.
   (Open: `Function`/`Iterator` currently still widen into `AnyVal` — a coherence wrinkle, undecided.)
5. **The conflated "JSON object" is being dissolved into a real hashmap.** Genuinely-dynamic
   string-keyed objects (HTTP request/URL/process/regex/env) now build a **`LinMap` (`TAG_MAP`)**, not a
   `LinObject` — consumers already dual-dispatch `TAG_MAP` (`obj[k]`, keys/values/entries, eq, toString).
   This drops insertion-order for those objects (hash order); the few order-sensitive cases use an
   explicit ordered map or a pair list (§2.6 — one of the five userland-visible changes, see the project
   doc §7.2).

**Consequences.**
- The "path-9" problem space is **deleted**, not patched: no flow inference, no boxed shadow, no
  per-occurrence reconciliation. The compiler is *smaller* (e.g. a −135-line Stage-6a dead-code sweep).
- **Performance is at ~parity, not faster — and that is the honest, measured outcome.** A cycle profile
  (project doc §0.1) shows ~85% of the reference workload (typed RAPTOR) is the **call/value axis**
  (closure/loop dispatch, control flow); representation touches ≤~4%, and `tagged_arith` is 0.0% (typed
  arithmetic fully inlines). So the reset is an **architecture + simplification** win that removes a
  whole class of dead ends and makes Go-style packed value layouts the model — *not* a RAPTOR speedup.
  The real perf lever (the call/value axis) is a separate project. §5.6 inline-array layout is retired
  (pointer-chase measured at 0.2%).
- **Not yet finished:** `LinObject` is not fully deleted. The genuine-dynamic producers are converted,
  but ~10 *known-shape* runtime result objects (`FileStat`, `MemInfo`, `Datagram`, `TimeComponents`,
  the `Error` `{type,message}` shape, …) are still built as `LinObject` because they are accessed via
  concrete record types after `is` narrowing (direct `lin_object_get`); making them `TAG_RECORD` requires
  refactoring each runtime intrinsic to return primitives and construct the typed record Lin-side (the
  named descriptor is a compile-time codegen global). That work is simplification-only (no perf gain) and
  is tracked but not committed to.

**Rejected alternatives.**
- **Keep ADR-062's flow inference and harden it.** Three union attempts and the map-value seam proved the
  packed-vs-boxed reconciliation does not converge; the boxed shadow is the root, and it had to be deleted
  rather than reconciled.
- **A true `Any` top type that holds handles.** Smuggling a live handle through a dynamic value type is
  unsound (RC/identity/serialization); generics + unions cover the real cases. See §2.5 / the compat guards.
- **A tracing GC to absorb the alloc traffic.** Measured CLOSED-NEGATIVE earlier (no workload is
  alloc-bound; the cost is work-per-alloc on the call/value axis), independent of this ADR.

**As-built (2026-06).** The reset landed its core goals (TAG_OBJECT deleted, records always packed,
no materialization on union boundaries), but two pieces of the stated end-state have not yet been
reached and should not be treated as already done:

1. **The repr lattice still runs.** `repr::analyze` (`lin-ir/src/repr.rs`) is still a full union-find
   carry-class + seed + lattice-`join` dataflow pass with a fixpoint fold and a debug oracle check.
   The stated "repr.rs is a pure layout calculator" is aspirational: SumNode, NullableRecord, and
   TailCall-coerce cases still require the flow-sensitive join to resolve their representation.
   Collapsing this to a pure `type → Layout` function requires either resolving those edge cases or
   explicitly accepting them as permanent flow-sensitive exceptions.

2. **The sealed-eligibility gate is duplicated 4–5 times.** The predicate that decides whether a
   record is packed (`sealed_fields` / `is_sealed_scalar_repr` / `field_packed_scalar`) exists
   hand-copied in `codegen/types.rs`, `repr.rs`, `lower.rs`, `monomorphize.rs`, and `escape.rs`,
   maintained by `// Kept byte-identical` comments. This is the "decided in N places" fragility the
   reset was meant to end.

Both are tracked as consolidation debt in `docs/TODO.md` Wave B. Do not trust the "single owner /
no flow-sensitive choice" prose above as a description of the current code — read `repr.rs` and the
gate predicates directly.

## ADR-070: Object-literal arguments are checked against concrete record parameters

**Status**: Accepted.

**Context**: Surfaced while writing `std/datetime` (whose records carry non-default integer-typed
fields). In `infer_call` (`crates/lin-check/src/checker/call.rs`), an object literal passed *directly*
as a call argument was routed through expected-type-directed `check_expr` only when the parameter was
a `Type::Map` — a structural `Type::Object` record parameter fell through to bottom-up `infer_expr`.
So a field-value literal never adopted its expected field type: `readY({ "y": -44 })` against
`(r: { "y": Int64 })` typed `-44` as the `Int32` default (spec §21), which codegen then
**zero-extended** into the i64 field slot — `-44` read back as `2^32 − 44`. Binding the literal to a
typed `val` first was correct (it went through the directed path), so only the direct-argument case
was affected.

**Decision**: Extend the call-argument routing condition to include concrete (TypeVar-free)
`Type::Object` parameters: `matches!(param_ty, Type::Map { .. } | Type::Object { .. })`. The
`check_object_against` Object arm already self-gates — it directs only when it changes the outcome
(discriminant literals, sealed records, field widening) and otherwise returns `None` to fall back to
inference — so this is safe for plain structural records and only fixes the missing
expected-field-type push-down.

**Consequences**: Negative (and any non-Int32-default) integer literals in direct object-literal
arguments now adopt their declared field width. Regression guard:
`test_fmt_negative_int64_field_in_direct_object_arg` in `crates/lin/tests/integration.rs`.

## ADR-071: The formatter parenthesises greedy-tailed binary operands

**Status**: Accepted.

**Context**: Surfaced while writing `std/datetime`, whose civil-date math uses `(if … else …) / N`.
`fmt_binop_operand` (`crates/lin-parse/src/formatter.rs`) only wrapped `BinaryOp` and `Coalesce`
operands. An `if`/`match`/bare-lambda/block operand fell through unwrapped, but these parse their
trailing branch by consuming a full expression, so as a binary operand they bind looser than the
operator. `(if c then y else z) / 400` re-emitted as `if c then y else z / 400`, which reparses
`z / 400` into the `else` — a silently different value. The formatter's contract is to never change
program meaning, so this is a soundness bug, not a style nit.

**Decision**: In `fmt_binop_operand`, unconditionally parenthesise an
`Expr::If`/`Match`/`Function`/`Block` operand. Always-wrapping is the only locally-sound rule: the
operand carries no "is there anything to my right" context at that point, and both sides are unsafe
(left as above; right when the whole binary expression is itself followed by more, e.g.
`(x * if c then a else b) + 1` would swallow `b + 1`). It is idempotent.

**Consequences**: One committed benchmark (`object_equality.lin`) re-canonicalised to add the
now-required parens around `matches + (if … else …)` — value-identical, just explicit. The formatter
corpus run-equivalence gate (`crates/lin/tests/integration.rs`) stays green; regression guard:
`test_fmt_parenthesizes_if_as_binary_operand`.

## ADR-072: Mixed-integer-width arithmetic widens to the result type

**Status**: Accepted.

**Context**: Surfaced while writing `std/datetime`. In `compile_binary_op_values`
(`crates/lin-codegen/src/codegen/arith.rs`), when two integer operands had different widths the
narrower was extended to the *wider operand's* width. But the checker's mixed-signedness widening rule
(`widen.rs`) takes the RESULT past both operands — `Int32 + UInt8`, and even `Int32 + UInt32` (both
32-bit), yield `Int64`, because neither operand's type can represent every value of the other. The op
then ran at the operand width and produced an `add i32` feeding an `i64` box/return slot — an LLVM
type mismatch that failed the build (and would miscompile if it slipped through). `lin check` passed
(the checker's result type was correct); only codegen was wrong.

**Decision**: In the integer-width reconciliation, compute the target width as
`max(lhs_width, rhs_width, result_width)` — folding the result width in **only for arithmetic**
(`Add`/`Sub`/`Mul`/`Div`/`Mod`); comparisons (Bool result), bitwise, and shift keep the operand width
as before. Build the target LLVM int type from the *width* (`8/16/32/64 → iN_type()`), NOT from a
`Type` — an operand's LLVM value width can transiently exceed its static type's width, and deriving
the target type from a `Type` made the recursive dispatch fail to converge (an observed stack overflow
compiling the chained shift/or in `std/bytes` `u32FromBe`). Building from the width guarantees both
extended operands land at exactly the target width, so the recursion terminates. Sign- vs zero-extend
still follows each *source* operand's signedness (an unsigned UInt32 4e9 widens to 4e9, not negative).

**Consequences**: Mixed-width integer arithmetic compiles and computes at the checker's result width.
Regression guard: `test_mixed_integer_width_arithmetic_widens_to_result` in
`crates/lin/tests/integration.rs`. Full workspace + stdlib/examples suites stay green.

**Record-field types — resolved as: keep `Int64`** (the `std/datetime` field-width decision, see ADR-075). `weekday` returns the
numeric-literal-union `Weekday = 0 | … | 6` (the `match` narrows the wide intermediate to the small
type, which lowers to i32). The `Date`/`Time` record *fields* stay `Int64` rather than `UInt8`/`UInt16`,
because reading a narrow field back into the civil-date math silently overflows (§21: a suffixless
literal adopts the narrow operand's width, so `153 * month` runs at `UInt8` width). The explicit
`to*` integer-narrowing family (the `Int64`-input overloads, ADR-075) is the boundary tool for storing a wide result into a narrow field, not a
licence to make hot-path numeric fields narrow.

## ADR-073: `narrowTo*` — explicit `Int64 → fixed-width` narrowing casts — *folded into ADR-075*

> **Folded into ADR-075 (2026 rationalisation).** The separate `narrowTo*` family
> was reversed: it is folded into the `to*` family as `Int64`-input overloads
> (resolved by the numeric-conversion tie-break of **ADR-075**) — `toUInt8(v: Int64)`,
> `toInt32(v: Int64)`, etc. The truncation semantics (two's-complement `as`-cast)
> are unchanged; only the spelling collapsed from two name families to one.
>
> The accompanying decision still stands: **`std/datetime` keeps `Int64` record
> fields.** Right-sizing them would be unsafe because, per §21, a suffixless integer
> literal adopts the *narrow operand's* width, so a narrow field read back into
> civil-date arithmetic silently overflows (`153 * month` at `UInt8` width). See
> ADR-072 for the mixed-width arithmetic rule this rests on.

## ADR-074: Function overloading — statically-resolved, type-directed, all-arguments dispatch

**Status**: Accepted.

**Context**: Lin binds a function name to exactly one value. Defining a second function with the same
name silently overwrote the first (`TypeEnv` is a flat `IndexMap<String, VarInfo>`; `define` is a plain
`insert`), and a call resolved its callee by **name alone** — argument types were checked *against* the
resolved type, never used to *select* it. This precludes the common idiom of one conceptual operation
with several concrete shapes (`area(c: Circle)` / `area(r: Rect)`, `encode(s: String)` /
`encode(n: Int32)`), forcing artificial name suffixes (`areaCircle`, `areaRect`). The backend, by
contrast, was already overload-ready: monomorphization mangles specialized generics into per-type
symbols (`identity$Int32`), and codegen looks functions up by string name (`module.get_function`). The
only true blockers were in `lin-check`: the one-name-per-scope environment, and the resolve-callee-then-
check-arguments inference order.

**Decision**: Add **function overloading** — multiple top-level functions (or function-typed `val`s in the
same scope) may share a name, distinguished by their **parameter types**. Resolution is:

1. **Type-directed and over *all* arguments.** The selected overload is a function of the full tuple of
   argument types, not just the receiver/first argument. `combine(1, 2)` and `combine(1, "x")` pick
   different overloads. (We considered first-argument-only single dispatch — cheaper, fits dot-syntax —
   but chose all-argument dispatch for expressiveness; the cost is the inference-order change below.)
2. **Static only.** The overload is chosen at compile time from the static types of the arguments and
   baked into a fixed call target. There is **no** runtime tag dispatch to select an overload.
3. **Union ambiguity is a compile error.** An argument is matched by its static type *as a whole*. A
   union argument `A | B` is applicable to a parameter only if the *entire* union is assignable to it; a
   union that would select different overloads for different members matches none and is rejected. This
   is what keeps (2) honest — the compiler never silently inserts a runtime branch.

**Registration (`lin-check`)**: A name may bind an **overload set** of functions instead of a single
`VarInfo` (`VarInfo.overloads: Vec<OverloadAlt>`, each alternate carrying its own slot + function type).
Rules:
- Only **functions** overload. A name cannot be both a non-function `val` and an overload set, and a
  non-function binding still cannot be redefined (unchanged shadowing rules for values).
- Two overloads with **identical parameter-type signatures** are a duplicate-definition error — the
  return type is never consulted during dispatch, so it cannot disambiguate.
- Overloading is **scope-local**: an overload set lives in one scope; an inner binding of the same name
  shadows the whole set as today.
- The function pre-scan registers each definition via `define_fn_overload`; the per-val bind
  (`bind_pattern`) re-binds each definition to its OWN forward-declared slot, matched by parameter type
  (tolerant `types_compatible`, first still-unbound candidate wins) so each overload keeps a distinct
  slot — hence a distinct FuncId and LLVM symbol.

**Call-site resolution (`lin-check`, `checker/call.rs`)**: For `f(a₁…aₙ)`:
1. If `f` resolves to a **single** binding, behave exactly as before (fast path; no inference reorder,
   no behaviour change for existing programs).
2. If `f` resolves to an **overload set**:
   a. Infer all argument types first via a SPECULATIVE pass that is rolled back (scopes truncated,
      stream-consumption restored) so the real arg-checking runs exactly once with no double side
      effects. Lambda (function-literal) args are left untyped and treated as wildcards for selection,
      then checked for real against the chosen signature.
   b. **Applicability filter**: keep candidates whose arity fits (a complete call supplies between
      `required` and `params` arguments after default-filling, §15.6; a partial application supplies a
      prefix) and each of whose parameters the corresponding argument type is assignable to (whole-union
      rule above; the callback arity-width rule §5.5 applies inside an argument).
   c. **Most-specific selection**: candidate `A` dominates `B` iff every supplied-prefix parameter of `A`
      is at least as specific as `B`'s, where a concrete type is more specific than a generic `TypeVar`
      wildcard. Choose the unique dominator (so `f(3)` prefers `f(Int32)` over `f<T>(T)`).
   d. **Zero applicable** → `no matching overload for f(...)`, listing candidate signatures and the
      argument types.
   e. **≥2 applicable with no unique dominator** → `ambiguous call to f`, listing the tied candidates.

**Lowering & codegen**: Each overload is already a separate `TypedStmt::Val` with its own slot, so it
lowers to its own FuncId; a `Direct` call resolves through `global_fn_slots[slot]` independent of the
symbol name. The only requirement is a unique LLVM *symbol*: the checker mangles the overloaded
function's `TypedExpr::Function.name` to `base$<param-tokens>_<slot>` (reusing the monomorphizer's
naming style; the trailing slot guarantees uniqueness). The `TypedStmt::Val.name` stays the source name,
so exports and DWARF are unaffected. Functions that are *not* overloaded keep their plain symbol — no
ABI change, no mangling churn for the overwhelming majority of code. Codegen is otherwise unchanged.

**Interactions**:
- **Partial application** (§15.2): `f(x,)` over an overload set selects on the supplied prefix by the
  same applicability+specificity rules; if the prefix doesn't pin a single overload it is an ambiguity
  error. (Partial application of a non-overloaded function is unchanged.)
- **Default parameters** (§15.6): defaults are accounted for in the arity check, so an overload is a
  candidate at every arity its defaults permit. If two overloads tie only after default-filling, that is
  the ordinary ambiguity error.
- **Generics/monomorphization**: a generic overload still specializes per call as today; overloading only
  changes *which* candidate is selected before specialization runs.
- **Cross-module**: supported. `ModuleSignature` carries an `overloads` map (name → each member's
  function type + the exact mangled symbol the exporting module emitted). A dependent seeds these into
  `Checker.import_overloads`; the `import` handler registers the imported name as an overload set in the
  env (one slot per member, each `ImportSlot` carrying its symbol), so ordinary call-site resolution
  applies and each member lowers to its own `{module_key}_{symbol}` `Named` target. The one remaining gap
  is an overload set defined *within an import cycle* and used across that cycle: SCC Phase-1 seeding
  carries a single provisional type per name, so such a name falls back to single-signature resolution
  inside the cycle (acyclic imports — the overwhelming majority, including all stdlib use — are fully
  handled).

**Consequences**: Existing single-binding programs are byte-for-byte unaffected (single-binding fast
path, plain symbols). New surface area is concentrated in `lin-check` (overload-set environment +
selection algorithm) where the risk lives; IR/codegen changes are additive name-mangling. Two new
diagnostic classes (`no matching overload`, `ambiguous call`) plus duplicate-signature detection.
Spec §14.6 documents the user-facing rules; integration tests cover resolution by each argument position,
no-match, union-spanning rejection, ambiguity, concrete-over-generic preference, and the default/partial
interactions. `examples/overloading/` is a runnable demo.

## ADR-075: Numeric-conversion tie-break for overload resolution

**Status**: Accepted. Refines ADR-074.

**Context**: ADR-074 selects the unique *most-specific* applicable overload, where specificity is the
subtype order. That order is total for numeric types of the **same signedness** (`UInt8 <: UInt16 <:
UInt32 <: UInt64`), so an exact-width argument already resolves correctly — `toBe(uint32Value)` picks the
`UInt32` overload over the also-applicable `UInt64` one. But two numerics of **different signedness** are
mutually incomparable: a narrower value widens into *both* (`UInt16` is assignable to `UInt64` *and* to
`Int64`), and neither parameter is a subtype of the other, so subtype specificity finds no winner and the
call is rejected as ambiguous. This blocked the natural stdlib cleanup of folding the signed-input
`narrowTo*` family into the unsigned-input `to*` family as overloads (the `UInt64` vs `Int64` pair is
exactly the incomparable case). Empirically confirmed: `f(UInt16)` over `f(UInt64)`/`f(Int64)` → ambiguous.

**Decision**: Add a **numeric-conversion tie-break** that runs only *after* subtype specificity fails to
produce a unique winner (so it never changes a case ADR-074 already resolved, and a former hard ambiguity
can only become a resolution, never a regression). Among the applicable candidates, rank by how cheaply
each argument converts to its parameter and apply the "better function member" rule: candidate `A` beats
`B` when, over the supplied arguments, every conversion into `A` is no more expensive than into `B` and at
least one is strictly cheaper. A unique maximal candidate wins; otherwise the call stays an ambiguity
error.

Per-argument conversion cost (`numeric_conv_cost`, `checker/call.rs`):
- exact type match → `0`;
- same sign-class widening (signed→signed, unsigned→unsigned, float→float) → `1 + width-gap` (cheapest
  non-exact);
- cross-signedness int widening → `10 + gap`; int→float → `20 + gap`; float→int → `30 + gap`;
- any non-numeric or unknown conversion → a single neutral constant, so non-numeric argument positions
  never drive the ranking — a record-vs-record tie (ADR-074's ambiguity case) stays ambiguous because
  both candidates share that neutral cost at every position.

**Consequence for the stdlib (ADR-073 reversal)**: the `narrowTo*` family is folded into `to*` as
`Int64`-input overloads (`toUInt8(v: UInt64)` + `toUInt8(v: Int64)`, etc.). Resolution now reads
intuitively: an **unsigned** argument prefers the unsigned (`UInt64`) overload — the old `to*` truncation
of an already-unsigned value; a **signed/computed `Int64`** argument prefers the signed overload — the old
`narrowTo*` two's-complement truncation; an `Int32`/narrower-signed argument is applicable only to the
`Int64` overload (signed→unsigned is not implicit), so it resolves there unambiguously. `toInt32` gains an
`Int64` overload alongside its `Float64` one (disjoint, no tie-break needed). The narrowing semantics are
unchanged — only the spelling collapses from two name families to one overloaded family.

**Consequences**: One new, self-contained ranking pass in `select_overload`; no IR/codegen impact. The
tie-break is deliberately conservative — it differentiates *only* numeric widenings, leaving every other
ambiguity (records, unions, generics already handled at the specificity tier) exactly as ADR-074 left it.
Spec §14.6 notes the numeric preference. Regression tests cover same-signedness selection, signed/unsigned
selection of the incomparable pair, and the unchanged record-ambiguity error.

## ADR-079: Destructuring lambda parameters (bare + parenthesized)

**Status**: Accepted.

**Context**: A `Param` already carries a full `Pattern`, and the parser's `parse_param` already runs
`parse_binding_pattern`, so a *parenthesized* destructuring parameter such as `({ name, age }) => name`
parsed and — for OBJECT patterns — bound correctly. Two gaps remained:

1. **Array-pattern params never bound.** `([a, b]) => a` parsed but the checker only emitted a
   destructuring preamble for `Pattern::Object`, so `a`/`b` were reported as undefined variables.
2. **Bare destructuring forms didn't parse.** `[a, b] => a` (no surrounding parens) hit
   `expected RParen, got Arrow`, because the bare-lambda recognizer `is_bare_lambda` matched only a
   single `Ident` followed by `=>`. The motivating idiom is a map-entries-style iteration —
   `entries.for([routeId, stopP] => …)` — which should read as cleanly as the single-ident form.

**Decision**: Support destructuring lambda parameters for BOTH array and object patterns, in BOTH the
bare (single-param, argument-position) and parenthesized (also multi-param) forms.

- **Checker / lowering (gap 1).** Function-entry binding for ALL non-`Ident` param patterns is unified
  in one helper, `Checker::bind_destructure_param`, used by both `infer_function` and
  `infer_function_with_hints`. It emits the SAME typed statements the `val { … } = …` / `val [ … ] = …`
  forms emit in `check_stmt` — `TypedStmt::Destructure` for objects and `TypedStmt::ArrayDestructure`
  for arrays — into a body preamble (the existing `param_destr_stmts` → `Block` wrap). Element types
  come positionally from a tuple/`FixedArray` param type (`[T0, T1]` → `a: T0`, `b: T1`), or from the
  array element for an `Array(T)` param (`T[]` → each element `T`), or the `AnyVal` wildcard otherwise.
  Nested patterns (`[a, [b, c]]`, `{ p: { x } }`) recurse through fresh intermediate slots, and a
  `...rest` array element binds a sliced tail — exactly to the extent the `val`-destructuring path
  already supports. Sharing one code path keeps params and `val` destructuring consistent for free.

- **Parser (gap 2).** `is_bare_lambda` now also returns true when the upcoming tokens are a
  BRACKET-BALANCED `[ … ]` or `{ … }` (counting nested `[]`/`{}`) immediately followed — skipping
  newlines — by `=>`. The balanced-close-then-`=>` scan (`balanced_close_then_arrow`) is what
  distinguishes a bare destructuring lambda from an array/record LITERAL argument: a `[1, 2]` or
  `{ "a": 1 }` with no trailing `=>` has no arrow and stays a literal. `parse_bare_lambda` then parses
  the pattern with the same `parse_binding_pattern` params use and builds a single-`Param` lambda. As
  before, this is recognised ONLY in argument position (ADR-006), so nothing outside argument position
  changes. The parenthesized multi-param path was already accepting destructuring params via
  `parse_param`; with gap 1 fixed it now binds.

**Consequences**: `[a, b] => a + b`, `([a, b]) => a + b`, `{ name } => name`, `({ name }) => name`,
and mixed multi-param lambdas (`(x, [a, b]) => …`) all parse, bind and run. Array/record literal
arguments are unaffected (verified by the literal-not-a-lambda regression). A destructuring param with
more elements than a tuple type provides binds the extra names to `Null` and is an array-OOB runtime
error at use — the same safe-by-default behaviour as `val [a, b, c] = [1, 2]` (no compiler panic). Spec
§ on lambda/parameter syntax documents both forms.
## ADR-077: Assignment-based index-place narrowing + stable place-path keys

**Status**: Accepted. Extends the index-place null-test narrowing (the `if m[k] != null then m[k]`
machinery in `checker/expr.rs`).

**Context**: A `{ K: V }`-map read is nullable by the safe-bracket rule (spec §6.1): `m[k] : V | Null`.
So the idiom "default the slot, then mutate it" —
```
m[k] = m[k] ?? []
m[k].push(x)
```
did not type-check: the second `m[k]` was still typed `V | Null`, and `.push` needs a non-null `V[]`
receiver. The existing flow-narrowing only fired inside an `if m[k] != null` branch; a plain assignment
recorded nothing, so the re-read stayed nullable. The motivating real case is the RAPTOR GTFS loader's
`addTransfer`, where the slot is keyed by a *nested* place (`transfers[row["from_stop_id"]]`) that the
original canonicalizer rejected outright.

**Decision** — two changes, both reusing the existing `PlacePath` / `IndexNarrow` / `index_narrowings`
stack so the same invalidation and scoping rules apply.

1. **Assignment-based narrowing.** When an index-assignment `m[k] = e` is checked
   (`infer_index_assign`), after the existing write-invalidation (clear narrowings rooted at the same
   base), if (a) the LHS canonicalizes to a stable `PlacePath::Index`, (b) the slot's *read* type is
   nullable (`V | Null` — the map idiom), and (c) `typeof(e)` is non-null (strictly more specific than the
   nullable read type — it is already checked assignable to `V`, so it is a `Null`-dropping subtype), we
   record `IndexNarrow { path, ty: typeof(e) }`. A later read of that same path then narrows to the
   assigned type. The narrowing persists FORWARD across subsequent statements in the block.

2. **Stable place-path keys.** `IndexKey` gains a `Path(Box<PlacePath>)` variant. `index_key_of_expr`
   (shared by `place_path_of_expr` and `lookup_index_narrowing`) admits a key that is itself a stable
   nested place (`row["from_stop_id"]` = `Index(Root("row"), StrLit("from_stop_id"))`); a key with a call,
   arithmetic, etc. stays rejected. `place_path_mentions` recurses into the nested key path, so reassigning
   ANY identifier in the key (e.g. `row`) invalidates the narrowing.

**Soundness / invalidation** — a recorded narrowing of `m[k]` is dropped when, between the assignment and
a later read:
- the base root identifier OR any identifier in the (possibly nested) key path is reassigned —
  `clear_index_narrowings_for` via `place_path_mentions` (now recursing into key paths);
- a write lands through the same base prefix (`m[j] = …`) — conservatively keyed on the root identifier;
- **a function call occurs** — `clear_index_narrowings_after_call` clears ALL index-narrowings after any
  `Call`/`DotCall` (a call could delete the key or re-key the map). This runs *after* the call's
  receiver/arguments are inferred, so the `m[k].push(x)` idiom is unaffected: the `m[k]` receiver read
  captures its narrowed type before `push` is dispatched;
- the enclosing **block** ends — `infer_block` records the stack depth on entry and truncates on exit, so a
  narrowing established inside an `if`/block never leaks past it (mirrors `infer_if`'s truncation).

When any precondition is uncertain we simply do not record / over-clear: a missed narrowing only re-widens
the read to `V | Null` (a usability nit), never a type hole. Both `IndexKey::Path` boxing breaks the
`PlacePath` ⇄ `IndexKey` recursion.

**Consequences**: Pure `lin-check` change; no IR/codegen impact (the narrowed read is the same TaggedVal,
only its static type tightens — identical to the if-test narrowing). One existing bare-record test
(`test_map_bare_record_value_coalesce_and_named_narrow`) was updated: a present-key `m["k"] ?? d`
immediately after `m["k"] = w` is now a "left operand is never null" error because the read narrows to the
assigned non-null record — the `??` default is genuinely dead. Spec §7.2 documents the rule. Regression
tests cover both positive idioms (simple + nested-path key) and the four invalidation classes (key/base/
nested-key reassignment, intervening call, different key, block-scope leak).

## ADR-076: Nested map writes auto-vivify absent intermediate levels

**Status**: Accepted.

**Context**: Bracket reads are safe and null-propagating (§6.1/§7.1): `m[k1][k2]` yields `Null` when any
level is absent. The write side was under-specified: a nested assignment `m[k1][k2] = v` whose intermediate
`m[k1]` was absent (a `{K: V}` map value typed `V | Null`) *silently no-opped* — the runtime `lin_map_set`
guards against writing into a null inner map, so the assignment compiled and ran but stored nothing. That is
a footgun: the statement's intent is to store, and it silently didn't. Requiring callers to hand-write
`m[k1] = m[k1] ?? {}` before every nested write is noisy and easy to forget.

**Decision**: A nested index-assignment auto-vivifies absent **intermediate map levels**. When lowering an
`IndexSet` whose object operand is itself an `Index` read of map type, that read is lowered as
*get-or-create*: read the level; if `Null`, construct an empty map of the level's statically-known value
type, store it back into its parent, and continue. This recurses outermost-first so every intermediate map
level of an arbitrarily deep `m[a][b][c] = v` is created. The final-level set assigns the leaf unchanged.

Scope is deliberately bounded to **map** intermediates (`Type::Map`): records are total (their fields always
exist, nothing to create) and arrays cannot be vivified by key (an out-of-range array index stays a runtime
error, §7.1). **Reads are unchanged** — they null-propagate and never mutate. The read/write asymmetry is
intentional and is the design's core: a read retrieves (absence is a valid `Null` answer); a write stores
(so it must ensure the path).

**Implementation**: Lowering-only, in `lin-ir` (`lower/expr.rs`, the `IndexSet` path) — no new IR opcode, no
codegen change, no runtime change. The get-or-create is emitted with existing instructions (`Index` read,
null-test branch, `MakeObject` for the empty map keyed by the level's value type, `IndexSet` store-back). The
level's map type is derived from the *parent container's* static type rather than the `Index` node's
`result_type`, which the checker can erase to a bare `TypeVar | Null` for a map-of-map read. RC care: the
created intermediate is a fresh `+1` owner stored via `IndexSet` (which retains); the parent is taken as a
*borrowed* write-through base so the per-scope release stays balanced (no over-release of e.g. a re-borrowed
TCO parameter). Verified leak/UAF-free against the existing RC regression suite.

**Consequences**: `m[k1][k2] = v` "just works" with no `?? {}` boilerplate and never silently drops a write.
The deeper nested-write paths in real code (e.g. the RAPTOR `ConnectionIndex = { StopId: { UInt8: … } }`)
become direct assignments. The only behavioural change is that a write that previously no-opped now succeeds;
no program that relied on the silent no-op (there is no sound reason to) is affected.

## ADR-078: Inner-scope shadowing is a hard compile-time error

**Status**: Accepted.

**Context**: Prior to this ADR, a binding introduced in a nested scope (a lambda body, an `if`/`match`
arm, an inner function parameter) could reuse any name already visible from an enclosing scope without
warning. ADR-074 noted that "shadowing rules for values … [are] a precedent for overloading" and left the
door open, but practical experience showed that accidental shadowing is a common source of subtle bugs:
a developer adds an import or a top-level `val`, forgets an inner binding of the same name, and silently
changes which value the inner scope references.

**Decision**: Reuse of an outer binding's name in a strictly inner scope is a **hard compile-time error**:
`"<name> shadows a binding from an enclosing scope"`. The restriction applies to:
- `val` / `var` bindings whose enclosing block already has the name in scope.
- Function and lambda parameters that match a name visible in the enclosing scope.
- Destructuring pattern bindings (object-field captures, rest-bindings, match-arm captures).

The restriction does **not** apply to:
- **Same-scope sequential rebinding** — two `val x` statements in the same block are not inner-shadows-
  outer; the second merely updates the environment at the same depth.
- **Sibling-scope reuse** — two adjacent lambdas (e.g. `.map(x => …).filter(x => …)`) each start a
  fresh scope at the same nesting depth; neither shadows the other.
- **Synthetic / internal names** — names beginning with `__destr_`, `__param_`, `$`, or `lin_`, and
  the wildcard `_`, are exempt (these are compiler-generated or intentionally throwaway).
- **Forward-declared recursive bindings** — a function body that references its own pre-scanned slot
  is exempt (the slot was placed by the pre-scan, not by an inner definition shadowing an outer one).

This reverses the implicit permissiveness noted in ADR-074 ("shadowing rules for values"). ADR-074's
actual feature (function overloading) is orthogonal and unaffected: overloaded functions in the **same**
scope all live in the same overload set, which is a different mechanism from inner-scope shadowing.

**Implementation**: `Checker::check_shadowing` in `crates/lin-check/src/checker/mod.rs` compares the
`def_depth` of any found binding against the current innermost scope depth. A binding found at a strictly
shallower depth triggers the diagnostic. The check is called at every binding site: function/lambda
parameters (`function.rs`), `val`/`var` statements (`stmt.rs`), and destructuring patterns
(`pattern.rs`).

**Consequences**: All `.lin` files in the corpus that used accidental shadowing required a rename of the
inner (shadowing) binding. The outer / imported binding is never changed. Spec §6.4 documents the rule.
Regression tests: `test_shadowing_nested_val_is_rejected`, `test_shadowing_lambda_param_is_rejected`,
`test_shadowing_sibling_lambdas_same_param_accepted`, `test_shadowing_same_scope_reuse_accepted` in
`crates/lin/tests/integration.rs`.

## ADR-080: Delimiter-aware top-level error recovery

**Status**: Accepted.

**Context**: After a top-level statement fails to parse, `Parser::parse_module` calls `synchronize()`
to skip ahead to the next statement so a single error doesn't cascade. The original `synchronize()`
stopped at the first Newline/Dedent OR the first statement-starting keyword (`val`/`var`/`type`/
`import`/`export`). That interacts badly with ADR-003: INDENT/DEDENT/Newline are SUPPRESSED inside
`( ) [ ] { }`. So a syntax error DEEP inside a delimited group (e.g. a broken lambda passed to
`xs.for( … )`, whose body spans many lines and contains an indented `var`/`val`) leaves the next
keyword *inside* the still-open group. `synchronize()` stopped there and `parse_module` resumed
parsing in the middle of the broken construct — mis-parsing every line after it, never reaching the
real top-level declarations below, and producing a cascade of garbage diagnostics plus spurious
"unknown type" errors for `type`/`val` declarations the parser never registered.

**Decision**: Make `synchronize()` recover to a genuine top-level boundary. A statement keyword is
accepted as a recovery point ONLY when it is at module column (column 1); an indented keyword
(column > 1 — i.e. inside the broken construct) is skipped like any other token. A Newline/Dedent
remains a stop, and is always safe because (by ADR-003) such a token can only appear once we are
back OUTSIDE every delimiter group. Together these skip PAST the entire broken delimited group before
resuming, so the declarations after it still parse and register.

**Why column, not a depth counter**: the opening brackets were already consumed before `synchronize()`
runs, so a depth counter started at zero inside `synchronize()` cannot tell it is inside an unclosed
group; a *running* parser-wide counter would be corrupted by the save/restore backtracking the postfix
parser uses (ADR-005). Tokens already carry a 1-based `column`, and Lin's top-level declarations are
always at column 1, so the column test is both self-contained and robust.

**Consequences**: A localized syntax error now degrades gracefully — one diagnostic at the real
location, and the rest of the module (including types declared below the error) still parses, so the
checker no longer emits spurious "unknown type" cascades. Pure `lin-parse` change to `synchronize()`;
the hang-regression suite (which guards termination/progress) and the full workspace suite stay green.
A parser regression test asserts a `type` declaration after a broken delimited construct is still
produced.

## ADR-081: Condition-only `while(() => Boolean)` loop overload

**Status**: Accepted.

**Context**: Lin's `while` was a single iterable combinator (`<T>(src: T[] | Iterator | Stream, f: (T, Int32) => Boolean) => Null`), requiring a collection to iterate over. The imperative pattern `while cond { body }` was not expressible directly — users had to reach for `range(0, n).for(...)` with a sentinel or write a manual tail-recursive function.

**Decision**: Add a second `while` overload to `std/iter` using ADR-074 overload resolution:

```lin
export val while = (f: () => Boolean): Null =>
  whileLoop(f)

val whileLoop = (f: () => Boolean): Null =>
  if f() then whileLoop(f) else null
```

The 1-arg form takes a zero-argument closure and loops until it returns `false`. It is a pure-Lin tail-recursive function: the `whileLoop` helper's self-call is in tail position, so the TCO alloca/loop transform (ADR-016) applies — the stack is constant regardless of iteration count.

**Why a private helper name**: the exported `while` calls `whileLoop`, whose name does NOT end in `_while`. The IR lowering's `combinator_callee_name` function identifies intrinsic combinators by the trailing `_while` symbol component; using a distinct helper name ensures the recursive body is lowered as a plain function call, never routed through `lower_while` (which expects ≥2 args and would panic on a 1-arg call).

**IR arity gate**: as a defensive measure, `combinator_callee_name` now also gates on `args.len() >= 2` before returning `"while"` for an import or intrinsic slot. This prevents any future stdlib refactor that accidentally routes a 1-arg call through the combinator path from reaching `lower_while` and panicking at `args[1]`.

**Monomorphizer overload-body fix**: when two overloads share the same source name (`"while"`), the monomorphizer's `find_exported_fn` call previously returned the first same-named export — giving the 1-arg import slot the 2-arg body (a thin `lin_while` intrinsic wrapper). The monomorphizer then re-homed the 1-arg slot to `lin_while` and triggered the panic. The fix: pass the import binding's `symbol` field (the exact mangled LLVM name, `Some("while$..._<slot>")` for overload members) to `find_exported_fn`, which now pins the lookup to the body whose `TypedExpr::Function.name` matches, preventing cross-overload body confusion. A parallel fix applies to the rehome-import-of-import path in `classify_origin_slot`.

**Consequences**: `while(() => cond)` is the idiomatic imperative loop. The existing `xs.while(pred)` (2-arg) form is byte-for-byte unchanged. A single `import { while } from "std/iter"` gives both forms.

## ADR-082: Forward-declare local recursive function-`val`s with a union (or Named/Object) return type

**Problem**: a LOCAL (nested-in-a-function-body) recursive function-`val` whose RETURN type is a union could not call itself — the type checker reported `Undefined variable`:

```lin
type T = { "x": Int32 }
val outer = (): T | Null =>
  val go = (n: Int32): T | Null =>
    if n < 0 then null else go(n - 1)   // Error: Undefined variable 'go'
  go(5)
```

The same `go` with a non-union return (`: Int32`), at the top level, or with a union *parameter* type all type-checked fine. Only the LOCAL + union/Named/Object-*return* combination broke. This blocks the idiomatic local tail-recursive helper returning `Trip | Null` (a `getTrip`-style scan).

**Root cause (type checker)**: a function body that is a block is checked by one of two paths. The default `infer_block` path calls `forward_declare_functions_in(stmts)`, which hoists every function-literal `val` (so a body can call itself / its siblings — local recursion). But when the *enclosing* function's declared return type satisfies `expected_pushes_into_branches` (true for `Union`, `Named`, `Object`, and sized-scalar types — ADR-034 bidirectional pushdown), the body is checked by the expected-type-directed block-push path in `check_expr` instead, which pushed a scope and checked the statements but **never called `forward_declare_functions_in`**. So the inner `go` was never hoisted, and its own body could not see it. A plain `Int32` return does not push into branches, so it took the `infer_block` path and worked — hence the union-only symptom. The fix adds the missing `forward_declare_functions_in(stmts)` to the block-push path, mirroring `infer_block` (`lin-check/src/checker/expr.rs`).

**Two codegen fixes the type-check fix newly reached** (both were latent — a local recursive union-returning function could not be written before, so these paths were unreachable):

1. **TCO arg→slot store offset for self-tail-recursive closures** (`lin-codegen/src/codegen/mod.rs`). A nested function is a *closure*: its physical param 0 is the implicit env pointer (`LinFunction.is_closure`), and the user-level `TailCall` args line up with `params[1..]`, not `params[0..]`. The TCO back-edge stored user arg `i` into `param_allocs[i]`, so the decremented counter landed in the **env** slot and the counter slot never changed → infinite loop. The store/load/release now offset by `env_offset = is_closure as usize`; the env slot (loop-invariant) is never updated nor released. Top-level functions are non-closures (offset 0), so their TCO is byte-for-byte unchanged.

2. **NullableRecord indirect-call ABI bridge** (`lin-ir/src/lower/call.rs`). An anonymous closure always returns a BOXED `TaggedVal*` (the `TypeVar(MAX)` ABI). When the declared result type is a nullable sealed record (`Trip | Null`, repr `Packed(NullableRecord)`), the repr pass would seed the call result as a RAW sealed-struct pointer even though the value is boxed; the downstream `is T` narrowing then called `lin_box_record` on the already-boxed value (double-box) → schema match failed → the record was mistaken for null. Fix (mirrors the existing SumNode indirect-call bridge directly above it): emit the call with `ret_ty = TypeVar(MAX)` so the repr pass seeds the result `Boxed`, then `Coerce` boxed → NullableRecord (codegen's reverse `nr_proj` path: TAG_NULL → null ptr, else `sealed_project_from` into a fresh packed struct). This also fixed a pre-existing wrong-result bug for *non-recursive* nested functions returning `T | Null` consumed by an `is T` check.

**Follow-up — TCO NullableRecord-ARGUMENT ownership rule** (`lin-ir/src/lower/coerce.rs`): the fixes above handle a NullableRecord *return*; this one handles a freshly-built record passed as a NullableRecord *accumulator argument* to a self-tail-call (`go(n - 1, { "x": n })`). The checker types an object literal as an UNSEALED `Object { sealed: false }`. When the param union is the RESOLVED form (`Union([Object{sealed:true,name:T}, Null])` — e.g. a nested closure whose env-captured signature carries the expanded record), codegen's reverse `nr_proj` Coerce already projects the unsealed object into a fresh packed struct matching the NullableRecord slot. But when the param union is the UNRESOLVED `Named` form (`Union([Named("T"), Null])` — a TOP-LEVEL directly-called `go` whose param type still names the alias), `nr_proj` calls `sealed_fields(Named("T"))` → `None` → falls through to `lin_box_map`, storing a BOXED TAG_MAP TaggedVal into a slot whose repr is `NullableRecord`. The slot's RC release (`emit_tco_release_old` / `emit_tco_release_final`) then calls `lin_sealed_release` on that boxed map, reading the TaggedVal's tag byte as a refcount header → the box is freed once too often: a use-after-free that read garbage at shallow depth (`got 33` instead of `got 1`) and SEGFAULTED deep. **Fix**: in `lower_coerce_arg`'s nullable-record-param branch, when the param is the unresolved-`Named` form and the arg is a fresh unsealed object with all-sealable fields, emit the boundary Coerce to a RESOLVED nullable union (built from the arg's own fields, sealed) so codegen takes the same `nr_proj` path the nested case uses — yielding a packed struct whose repr matches the slot. The projected value is fully owned (`register_owned`), so it is EXCLUDED from `arg_box_is_caller_owned_shell` (otherwise the tail-call shell-retain at `call.rs` would `lin_rc_retain` the struct once per iteration → a 32-byte/iteration leak, ASan-confirmed gone after the exclusion). The exclusion predicate `arg_projects_unsealed_into_nullable_record` is the single source of truth shared by the projection site and the shell gate.

**Scope / known limitation**: this enables MUTUAL local recursion (two inner function-vals calling each other) with union returns to *type-check*. Running mutual local recursion is gated by a separate, pre-existing closure-env construction-order limitation (the first closure's env is finalized with a null pointer to the second, which is built afterwards and never back-patched) — this affects non-union mutual local recursion too and is independent of this ADR. SELF-recursive local union functions (the motivating `getTrip` pattern) work end-to-end, including deep TCO.

## ADR-083: A packed record value retained/released at a union static type uses by-rc, never by-tag

**Context.** A `T | Null` union whose `T` is a sealed record is a **NullableRecord** (ADR-069 / repr Stage 3): physically a *raw nullable sealed-struct pointer* — `null` for the Null case, `*sealed_T` for the record — **not** a `TaggedVal*` box. Critically, a concrete `T` (a `PackedStruct`) and the `T | Null` slot it flows into share the **same physical representation** (a raw pointer), so `type_repr_differs(T, T|Null)` is `false` and the lowerer inserts **no Coerce/box**: a sealed `T` value is stored verbatim into a `T | Null` cell. The temp therefore keeps its `T` value while carrying a `T | Null` **static type** on the resulting `CellSet`/`Retain`/`Release` instructions.

This collided with codegen's RC dispatch, which fell back to a *type-only* test. The union-typed `Retain` checked the value's *repr* for `SumNode` / `NullableRecord` but **not** for `PackedStruct`, then fell through to `is_union_type(ty)` → `lin_tagged_retain`. `lin_tagged_retain` reads offset 0 of its argument as a **tag byte** and offset 8 as an **inner payload pointer** — but for a raw sealed struct, offset 0 is the *refcount* and offset 8 is a *field / descriptor pointer*. When the refcount happened to alias a heap tag value (e.g. `6` = `TAG_STR`), it incremented a stale string pointer → **use-after-free / segfault**. Symmetrically, `CellSet`/`FreeCell` released the *old* cell value with `emit_release`'s `Type::Union(_)` arm → `lin_tagged_release`, which `dealloc`'d the 56-byte sealed struct as a 16-byte `TaggedVal` box → **mismatched-size double-free**. The reliable trigger is a `while`-thunk closure capturing a `var last: Record | Null` (ADR-012: captured `var` = a heap cell) that BOTH assigns a record (`last = t`) AND calls a heap-touching function over a multi-map record in the same body — the call's refcount churn produces exactly the refcount value that aliases a tag.

**Decision.** RC dispatch is **repr-first, not type-first**. A value whose proven repr is **any** `Packed(_)` layout (`PackedStruct` / `PackedSealedArray` / `SumNode` / `NullableRecord`) is a raw heap pointer whose offset-0 `u32` is its **own** refcount, and is retained/cloned with `lin_rc_retain` (bump offset 0, null-safe) — **never** `lin_tagged_retain` / `lin_tagged_clone`, regardless of the instruction's static `ty`. This is exposed as `Repr::is_packed_pointer()` and gated **before** the `is_union_type(ty)` arm in codegen's `Retain` and `CloneBox`. Symmetrically, `emit_release` gains a NullableRecord arm (gated before the generic `Union` arm) that releases such a union value **null-guarded as a sealed struct** (`lin_sealed_release`), fixing the CellSet/FreeCell release-of-old of a `Record | Null` cell. The single invariant: **the representation of a value, not the static type of the instruction that touches it, decides whether RC goes through the tagged-box path or the raw-pointer path.**

**Consequences.** The captured-record-`var`-across-a-call-in-a-closure UAF/double-free class is fixed (ASan-clean, regression test `test_while_thunk_captured_record_var_across_heap_call_no_uaf`). The change is purely RC **routing** — it neither adds nor removes a retain/release, so it cannot alter refcount balance or leak behaviour (a separate, pre-existing per-iteration leak in `while`-closure sealed-array indexing is unaffected and out of scope). The `SumNode`/`NullableRecord` special-cases that already existed are now subsumed by the general `is_packed_pointer()` gate but kept explicit where they carry extra logic (the `NullableRecord` `CloneBox` null-guard forwards the same pointer).

## ADR-084: Seed exported `type` aliases across a cyclic-import SCC (follow-up to the SCC seed-and-recheck design)

**Status**: Accepted.

**Context**: Cyclic imports are type-checked as a strongly-connected component (SCC) via Tarjan + a seed-and-recheck fixed point (the "seed-and-recheck" design that ADR-078 in the project notes describes; `check_scc` in `crates/lin-compile/src/lib.rs`). Phase 1 provisionally checks each member and extracts its `ModuleSignature`; Phase 2 re-checks each member with the peer signatures seeded so cross-module references resolve to concrete types.

The seeding was **value-only**. `check_scc` collected `sig.exports` (functions/values) into a `provisional` map and threaded it into `import_types`, but it never collected `sig.type_exports` (exported `type T = ...` aliases) for the SCC peers. So when one cycle member did `import { T } from "./peer"` and used `T` in **type position** (e.g. a parameter annotation `(t: T)`), the peer's alias was not in `import_type_decls`, `register_imported_types` could not define it, and resolution failed with **`Unknown type 'T'`** — aborting even Phase 1 before any signature could be extracted. Acyclic imports already seeded `sig.type_exports` correctly; only the cyclic path was missing it.

**Decision**: Seed exported type aliases across the SCC, mirroring how exported functions are already forward-declared across the cycle.

1. **Phase 1 tolerance (`register_imported_types`, `crates/lin-check/src/checker/mod.rs`)**: when an imported name is NOT a known type decl AND its module is not in `fully_resolved_import_paths` (i.e. it is a peer still mid-resolution in the SCC), register a permissive placeholder — a fresh TypeVar — under the local name in the type env. This lets a cross-cycle type annotation check during Phase 1 so the member's signature can be extracted. A genuinely-undefined type imported from a *fully-resolved* module is excluded by the guard and still errors (acyclic resolution and `.sig`/cache semantics are unchanged). Registering a phantom alias for a name that is actually a VALUE import is harmless: the type and value namespaces are separate, and the alias is consulted only if the name is used in type position.

2. **Two-sweep Phase 1 + Phase 2 seeding (`check_scc`, `crates/lin-compile/src/lib.rs`)**: Phase 1 now runs in two sweeps. Sweep A extracts each member's `sig.type_exports` into a `provisional_types` map keyed by `(import-path-string, type-name)`. Sweep B re-checks each member with `provisional_types` seeded into `import_type_decls`, so cross-cycle type annotations resolve to their **real structural type** rather than the placeholder; only then are the provisional VALUE signatures accurate. Phase 2 seeds both `provisional` (values) and `provisional_types` (type aliases) via `check_module_with_seeded_imports`.

**Why the second sweep matters (representation, not just resolution)**: a function whose parameter is a peer record must advertise that record's *concrete representation* in its signature. If sweep A's placeholder TypeVar leaked into the value signatures, the caller would box the argument as a map while the callee reads it as a sealed record (ADR-057) — a silent representation mismatch that type-checks but reads garbage at runtime. Re-deriving the value signatures with the real aliases seeded keeps caller and callee in agreement (verified: the caller emits `lin_sealed_alloc` and the callee reads the sealed field offset).

**Consequences**: an exported `type` alias defined in one cycle member and used in type position by another member of the same SCC now resolves, including 3-module cycles (a type defined in A used in C) and type aliases that reference each other across modules (`Outer` wraps peer `Inner`). Single-module (acyclic) resolution, genuinely-undefined-type errors, and `.sig`/cache invalidation are unchanged.

## ADR-085: Expected-result-type-driven generic inference, propagated through method chains

**Status**: Accepted.

**Context**: Lin's call-site generic inference was historically ARGUMENT-DRIVEN only — a function's
type parameters were solved purely from the inferred types of its supplied arguments, never from the
type the call's RESULT is expected to have. This left the TS-faithful, fully-unannotated form of an
entries-builder un-typecheckable:

```lin
type M = { String: UInt32 }
val build = (stops: String[]): M =>
  stops.map(stop => [stop, 100]).fromEntries()   // Object.fromEntries(stops.map(...))
```

`fromEntries<T>(pairs: [String, T][]): { String: T }` has `T` appearing ONLY in its return, so the
arguments alone never solve it; and `stops.map(stop => [stop, 100])`'s lambda return `[stop, 100]`
inferred bottom-up as the unioned ARRAY `(String | Int32)[]`, never a tuple. The chain only worked
with an explicit lambda-return annotation: `stops.map((stop): [String, UInt32] => [stop, 100])`.

**Decision**: When a generic call (prefix `Call` or `DotCall`) has a known EXPECTED result type, use
it to drive type-parameter inference and propagate expected types into the (lambda) arguments and the
receiver:

1. **Stash the expected result.** `check_expr`, before falling through to `infer_expr` for a
   `Call`/`DotCall` whose context supplies a (non-`TypeVar`) expected type, stashes that type in a
   transient `Checker.expected_call_result` slot. `infer_call`/`infer_dot_call` CONSUME (`take`) it
   at the top so it applies only to the outermost call and never leaks into nested argument inference.

2. **Seed type-param substitutions from the expected return.** Before inferring any argument, unify
   the expected result against the function's DECLARED return type (`seed_subs_from_expected_result`
   → `collect_type_subs`), pre-binding the type parameters. `Named` aliases in the expected type are
   expanded first (so `M = { String: UInt32 }` unifies as a `Map`). `collect_type_subs` gained `Map`
   (`{ String: T }`) and record (`{ field: T }`) arms so a value/field type parameter binds.

3. **Compute per-argument expected types.** Each parameter's type is substituted with the seeded
   bindings, so a lambda argument is checked against a CONCRETE expected function type. For a lambda
   WITHOUT a written return annotation, `infer_function_with_hints` now checks the body against a
   concrete TUPLE (`FixedArray`) expected return (`expected_ret_drives_body`) — that is the one case
   the bottom-up path mis-infers (a 2+-element array literal unions instead of forming a tuple). So
   `stop => [stop, 100]` against expected `[String, UInt32]` forms a tuple.

4. **Propagate through method chains.** For a `DotCall` whose receiver is itself a call, the expected
   receiver type is derived from the method's first parameter under the seeded bindings and pushed
   down via `check_expr` (a speculative directed check that falls back to plain inference on
   failure). This carries `fromEntries`'s solved `T = UInt32` back to `stops.map(...)`'s expected
   element `[String, UInt32]`, which seeds `map`'s `U`.

**Fallback (unchanged bottom-up path)**: The seeding is purely an inference HINT — the existing
compatibility check at the tail of `check_expr` still validates the result against the expected type.
When there is no expected type, or the expected type leaves a parameter free, behaviour is exactly
today's argument-driven inference. Two soundness/representation guards keep the change conservative:

- **No back-propagation through a UNION return.** `collect_type_subs`'s Union arm matches every
  member against the whole expected actual, so seeding through `at<T, D>(…): T | D` would bind BOTH
  `T` and `D` from a single expected `Int32`, collapsing `at(9)`'s sound `Int32 | Null` to bare
  `Int32`. A union return is inherently ambiguous to invert, so it is excluded from seeding entirely.
- **A lambda's ACTUAL return overrides an expected-SEED.** The seed only provides the lambda's
  expected return; the body's real type is authoritative for the call RESULT. `seed_subs_from_expected_result`
  returns the ids it seeded; after a function argument is checked, any seeded id its return
  re-determines is dropped before re-collecting bottom-up. So `pts.map(p => { … })` bound to `Pt[]`
  seeds `U = Pt` (sealed) to type the lambda, but the lambda's UNSEALED record literal wins for the
  result representation (the boxed-`Object[]` → packed-`Pt[]` materialization path is preserved).

**Consequences**: The unannotated `stops.map(stop => [stop, v]).fromEntries()` (and the array-of-one
and empty-map-value shapes) type-check and run. Annotated lambda returns are unaffected. The full
`cargo test --workspace`, `lin test stdlib/ examples/`, and `lin fmt --check` suites stay green —
specifically the `at(i)` omitted-default soundness reject and the combinator boxed-result→packed
materialization tests, which exercise the two guards above.

## ADR-086: `keys` returns the map's NATIVE key type `K[]` (integer-keyed maps yield integer keys)

**Status**: Accepted. (Revised — the original decision returned stringified `String[]` keys for an integer-keyed map; that is superseded below.)

**Context**: A Lin index-signature map `{ K: V }` may carry a non-`String` key type — `{ UInt8: V }`, `{ DateNumber: V }` (UInt32), an integer-typed map, etc. The runtime stores integer keys as raw `i64` in `LinMap`'s Int slots. `std/object`'s `keys` was originally typed `(obj: { String: AnyVal } | {})` returning `String[]`, which (a) rejected any non-`String`-keyed map, then (b) — after the first revision of this ADR — accepted it but STRINGIFIED the keys (the int key `3` read back as `"3"`). Stringifying is lossy: the keys could no longer be used to re-index the map or in arithmetic. The goal is `{ K: V }.keys() : K[]`, returning the keys in their native type.

The obstacle: a `<K, V>(m: { K: V }): K[]` signature was thought unspellable because index-signature resolution (`resolve.rs`) rejected a non-`String`/non-integer/non-literal key. And even with the type, codegen reads a statically `K[]`-typed (e.g. `UInt8[]`) array as a FLAT packed-scalar array of width K, whereas `lin_map_keys` returns a BOXED `TAG_INT64` array — typing that boxed array as `UInt8[]` would misread a pointer-slot byte and crash. So returning `K[]` requires producing a FLAT width-K array, and the width K is known only to CODEGEN (the runtime knows the i64 storage but not the static width).

**Decision**: Four coordinated changes make `keys` generic over the key type and materialize a flat native-width array.

1. **Resolver (resolve.rs)** — the index-signature key may now also be a QUANTIFIED-GENERIC type parameter (a TypeVar in the ≥9001 range, which only a function's own `<K>` param resolves into; a free inference var still rejects). This lets `keys = <K, V>(obj: { K: V }): K[]` resolve to `Map { key: TypeVar(K), value }`. Sound because at each call `K` binds to the receiver's CONCRETE key type, which was itself already constrained to String/integer when that map type was built.

2. **Checker (intrinsics.rs / call.rs / compat.rs)** — `lin_keys` is typed `<K>({ K: V } | {} | AnyVal) => K[]`; the key var is SHARED with the return element, so a concrete-keyed Map arg binds it via `collect_type_subs`'s Map arm (which recurses into the key). For a record `{}` / `AnyVal` arg the key var stays unbound and `infer_call` defaults the result to `String[]` (records/AnyVal have string keys). A fixed `Object` record and an `AnyVal` value flow into the generic-keyed Map param via TWO compat arms gated TIGHT to a quantified-generic key (so they never admit an arbitrary `Object`/`AnyVal -> { String: V }` cross-shape assignment). A non-object argument (`keys(5)`, `keys("s")`, `keys([…])`) still rejects.

3. **Codegen (intrinsics.rs `Intrinsic::Keys`)** — when the result type `K[]` is a FLAT-SCALAR integer (a non-`String`-keyed map), box the receiver as a `TAG_MAP` and call `lin_keys_flat(map, elem_tag)`, where `elem_tag` is K's flat element tag (`flat_elem_tag`). The runtime builds a FLAT width-K scalar array directly from the map's raw i64 keys, narrowing each to K's width. For a `String[]` result (String-keyed map / record / AnyVal) the existing boxed path (`lin_tagged_keys` / `lin_map_keys`) is unchanged.

4. **Runtime (map.rs / array.rs)** — `lin_keys_flat(p, elem_tag)` resolves the `TAG_MAP` to its `LinMap` and builds a flat array via `lin_flat_array_from_i64_keys`, which allocates a flat array of the given `elem_tag` (its byte width drives `flat_elem_size_align`) and stores each i64 key narrowed to that width. The boxed `lin_keys_any` / `lin_map_keys` bridges still serve `String`-keyed maps and the internal `merge`/`pick`/`omit` re-index callers (which read `lin_keys_any`'s `String[]`), unchanged — including the integer-key stringification those bridges still perform for a `String[]` consumer.

**Consequences**: `{ UInt8: V }.keys()` returns a `UInt8[]` of native integer keys (`3`, `10`), usable to re-index the map (`m[k]`) and in arithmetic (`k + 1`). `{ DateNumber: V }` (UInt32) yields `UInt32[]`. A `{ String: V }` map, a plain record, and an `AnyVal` object all yield `String[]` exactly as before. `values`/`entries` were left unchanged here (both still returned `AnyVal[]`; superseded by ADR-090, which makes them generic over the native `K`/`V`). Non-object arguments still error. `merge`/`pick`/`omit`/`mapValues` (typed `{ String: T }`, using `lin_keys_any`) are unaffected.

## ADR-087: Chained nested-map index resolves the inner value type, not a fresh TypeVar

**Status**: Accepted.

**Context**: Indexing a nested map `idx: { String: { K: V } }` with `idx[a]` yields `{ K: V } | Null` (a nullable map, per the §6.1 safe-bracket rule). Chaining a second index, `idx[a][b]`, was producing `?T | Null` — an UNRESOLVED inference variable — instead of `V | Null`. Binding the intermediate first (`val inner = idx[a] ?? {}; inner[b]`) resolved `V | Null` correctly; only the chained form dropped the value type. The unresolved `?T` defeated downstream narrowing: `if c is Transfer then c["origin"]` failed because `c` was `?T | Null`, not the union the `is` test needs.

**Root cause**: in `infer_index`, the receiver of the outer index has type `{ K: V } | Null` — a `Type::Union`. The single-non-null-variant branch matched `Object`/`Array`/`FixedArray` to extract the element type but had NO `Map` arm, so a single-variant nullable map fell through to `_ => fresh_type_var()`. The directly-indexed Map case (a non-nullable `{ K: V }` receiver) extracts `V` correctly; the nullable-Map-via-union case did not.

**Decision**: add a `Type::Map { value, .. } => (*value).clone()` arm to the single-variant-union match in `infer_index`. The `Null` is re-added by the existing `flatten_union(vec![inner, Null])` wrap below, so the chained read resolves to `V | Null`, IDENTICAL to the bound-intermediate path. The change is conservative: single-index, array-index, string-index, `obj.field`, multi-variant-union index, and Null-propagation through index chains are all untouched (only the previously-`fresh_type_var()` single-variant-Map case changes).

**Consequences**: `idx[a][b]` over a nested map names the inner value type, so chained reads narrow and read fields correctly (the motivating RAPTOR connection-index shape). Verified by build+run that a chained read narrowed to a union variant reads its field back.

## ADR-088: Records are never represented as string-keyed maps

**Status**: Accepted.

**Context**: For most of the compiler's history, records and JSON objects shared a single runtime representation: a `LinObject` (later `LinMap`) string-keyed hash map. A sealed record in a dynamic slot was "materialized" into a `LinMap` on first access via the `materialize_*_to_map` family of helpers. This meant that a sealed record and a `{String:T}` dictionary were, at runtime, indistinguishable: both were `TAG_MAP`.

The representation-reset campaign (Stages 1–6) dissolved this fusion. Records are now laid out as packed structs with a fixed header (`[u32 refcount | u32 size | u64 heap_desc_ptr | u64 named_desc_ptr | fields…]`) and tagged `TAG_RECORD`. `TAG_MAP` is reserved exclusively for `{String:T}` index-signature dictionaries and `AnyVal`/JSON blobs. The `materialize_*_to_map` family was deleted in Stage 4c; view consumers (toString, JSON serialization, equality, thread transfer, HTTP) walk the record's named descriptor directly (`record_walk_fields` / `box_field_value` in `sealed.rs`). The array converters (`lin_sealed_ptr_array_to_tagged`, `lin_sealed_any_to_tagged`) and element reads (`lin_array_get_tagged` sealed arms) now produce `TAG_RECORD`, not `TAG_MAP`.

**Decision (Stage 5 — this ADR)**: formalise the invariant as a hard, enforced rule.

1. **Structural guarantee**: `lin_sealed_any_to_tagged`'s 0xFE inline arm was the last site producing `TAG_MAP` from a record; it now delegates to `sealed_elem_payload_to_record_box` (alloc + memcpy + retain heap fields), matching the 0xFE arm of `lin_array_get_tagged`. No code path from a sealed record (0xFD or 0xFE array, standalone struct, nested field) can produce `TAG_MAP`.

2. **Runtime debug guards**: `lin_sealed_ptr_array_to_tagged`, `lin_sealed_any_to_tagged` (0xFE arm), and `lin_array_get_tagged`'s SEALED_PTR/SEALED_ARRAY arms all carry `debug_assert!(out_tag == TAG_RECORD || out_tag == TAG_NULL, "record element must be TAG_RECORD, never TAG_MAP (ADR-088)")`. Zero cost in release; fires immediately in debug/ASan builds if a producer regresses.

3. **CI regression gate**: `sealed::repr_invariant_tests` (in `lin-runtime/src/sealed.rs`) builds 0xFD and 0xFE arrays with heap-field records, calls the converters and `lin_array_get_tagged`, and asserts every output tag is `TAG_RECORD`. A third test calls `lin_record_get_field` on a record with a nested sealed record field and asserts the result tag is `TAG_RECORD`. The invariant test is provably live: replacing `TAG_RECORD` with `TAG_MAP` in `lin_sealed_ptr_array_to_tagged` triggers a debug_assert abort and the `ptr_array_to_tagged_is_tag_record` assertion.

**Representation summary**: a sealed record at any dynamic slot is always `TAG_RECORD`; its payload is a raw `*sealed-struct` pointer. The named descriptor (at offset 16 in the struct header) enables field access by name without a string-keyed lookup. `TAG_MAP` means a genuine `{String:T}` dictionary or `AnyVal` JSON object; these two populations are now type-determined and non-overlapping at runtime.

**Supersedes**: the materialization-on-read approach used before Stage 4c, and any prior guidance to call `materialize_*_to_map` on a sealed record.

**Related**: ADR-069 (NullableRecord repr), ADR-063 (sealed-record arrays), ADR-083 (packed record at union static type), ADR-057 (sealed records design).

## ADR-089: Embedded lld + bundled static-musl sysroot on Linux

**Status**: Accepted.

**Context**: `lin build` (and therefore `lin run` / `lin test`) linked every program by shelling out to the system `cc`. A user who installed Lin via the VS Code extension on a Linux machine without gcc/clang got `could not build your program: the build toolchain could not be run (No such file or directory (os error 2))`. The `lin` binary itself is self-contained (LLVM is statically linked), so the C compiler was the only external requirement — and Lin only needs it as a *link driver*, never to compile C.

**Decision**: On Linux, link user programs as **fully static musl executables** with LLD **embedded in `lin`** and a small static musl sysroot shipped next to it.

- **Linker in-process, same LLVM**: with the `embedded-lld` cargo feature (`lin` → `lin-compile`), `crates/lin-compile/build.rs` compiles `src/lld_shim.cpp` (`lld::lldMain` with the ELF driver) and links `liblldELF.a` + `liblldCommon.a` from the LLVM 22 that llvm-sys already links statically (`liblld-22-dev` on apt.llvm.org). `lin` runs it as a child process of itself — `lin __lin-lld <ld.lld args>` — so lld's global state and exit-on-completion never touch the compiler process. Release builds enable the feature on Linux; dev builds needn't.
  - *Rejected — shipping rustup's `rust-lld`* (the first iteration): it is dynamically linked against rustc's `libLLVM.so` (≈200 MB; the toolchain was 271 MB on disk / 82 MB gzipped) and is a *different* LLVM version from lin's codegen, risking relocation/section-format skew between the objects LLVM 22 emits and the linker consuming them. Stripping those binaries with the runner's older binutils also made lld die silently.
  - *Rejected — a separate statically linked `ld.lld` 22*: same version, but a second copy of most of LLVM on disk; the embedded driver adds only the lld libraries to a binary that already contains LLVM.
- **Sysroot** (`<dir of lin>/toolchain/` or `$LIN_TOOLCHAIN_DIR`; assembled by `scripts/build-toolchain.sh`, shared by CI and developers): `sysroot/{crt1.o,crti.o,crtn.o,crtbegin.o,crtend.o,libc.a,libunwind.a}` from rustup's `<arch>-unknown-linux-musl` `self-contained/` directory, plus `sysroot/liblin_runtime.a` built for that musl target with its C deps (ring, mimalloc) compiled by `musl-gcc` — required, because the glibc compiler bakes in glibc-only symbols (FORTIFY `__*_chk`, `__isoc23_*`). `LICENSES/` carries notices for musl (MIT) and LLVM (Apache-2.0 WITH LLVM-exception; the exception covers the crt/libunwind/compiler-rt code embedded into user binaries).
- **Version stamp**: build.rs hashes every runtime source input (lin-runtime + lin-common sources and manifests, Cargo.lock) into `LIN_RUNTIME_STAMP` (`<version>+<fnv64>`); `lin __toolchain-stamp` prints it and the script writes it to `toolchain/STAMP` (last, so a half-assembled directory is rejected). `lin` uses a toolchain only on an exact match — a musl runtime built from other sources would link with a mismatched ABI.
- **Link line**: `ld.lld -static --no-pie --eh-frame-hdr -z noexecstack --build-id --gc-sections -o out crt1.o crti.o crtbegin.o prog.o --start-group liblin_runtime.a libunwind.a libc.a --end-group crtend.o crtn.o`. `--eh-frame-hdr` + `libunwind.a` keep Rust panics/backtraces working; the archive group lets musl's libc reference compiler-builtins inside the runtime archive.
- **Codegen triple is unchanged** (`x86_64-unknown-linux-gnu`, PIC). The emitted object only references `lin_*` runtime symbols plus a handful of plain C/libm functions (`memcpy`, `exit`, LLVM libcalls) whose C ABI is identical on glibc and musl; everything libc-specific lives in the runtime, which *is* built for musl. Switching triples would need the link decision to happen before codegen for no ABI benefit.
- **Why musl and static** rather than a glibc sysroot: a static glibc binary is unsupported territory (NSS, `dlopen`), and dynamically linking against the host glibc needs the host's crt files/`libc.so` linker scripts — the `libc6-dev` package we are trying not to require. rustup already distributes a complete self-contained musl sysroot. Static output also runs on any Linux of the same architecture (including Alpine/older glibc).
- **Selection** (`crates/lin-compile/src/toolchain.rs`, `choose_linker`): `LIN_LINKER=auto` (default) uses the bundled path when a usable toolchain is found on Linux, otherwise the system `cc` (always on macOS). The system toolchain is used regardless for (a) `--coverage`/PGO builds (clang's profile runtime), (b) programs with user `import foreign` libraries (a static musl executable cannot link glibc shared libraries, and host `.a` archives are typically built against glibc headers), and (c) an explicit `LIN_RUNTIME_LIB` (it names a host runtime archive for the `cc` path). `LIN_LINKER=bundled` is strict (errors instead of falling back); `LIN_LINKER=system` always uses `cc`.
- **Errors**: a toolchain that is present but unusable (missing files, stale stamp, `lin` built without the embedded linker) is reported — a warning plus `cc` fallback in `auto`, an error with `LIN_LINKER=bundled`, and appended to the "no C compiler was found" message if `cc` is missing too. A missing `cc` gives an install hint (clang for coverage/PGO) instead of `os error 2`. lld's `undefined [hidden|protected] symbol:` is classified like GNU ld's `undefined reference to`. `LIN_LINK_VERBOSE=1` prints the exact link command and the linker's raw status/output.
- **Dev flow**: the script writes to `<cargo target dir>/lin-toolchain`, deliberately *not* next to `target/debug/lin`, and the test harness sets `LIN_RUNTIME_LIB`, so `cargo test --workspace` keeps linking with `cc`. Bundled-toolchain integration tests run only against a fresh (stamp-matching) toolchain with an embedded-lld `lin`, and skip otherwise; CI's `bundled-toolchain` job sets `LIN_REQUIRE_BUNDLED_TOOLCHAIN=1` so a skip fails, and also runs the stdlib + example suites with `LIN_LINKER=bundled`.

**Consequences**:
- Building a release `lin` on Linux needs `liblld-22-dev` and a C++ compiler (for the shim); assembling the toolchain needs `musl-tools`. End users need neither.
- `LIN_RUNTIME_LIB` / `find_runtime_lib()` only apply to the system-`cc` path; the bundled path always uses `toolchain/sysroot/liblin_runtime.a`.
- `--debug` builds link statically too; DWARF is preserved (lld does not strip).
- linux-arm64 is not built in CI; the script supports `aarch64` hosts, so adding that matrix entry is a packaging change only.
  - Amendment: linux-arm64 is now built in CI (#40, #69).

**Related**: ADR-017 (runtime as a static archive), ADR-021 (`import foreign`).

## ADR-090: `values` / `entries` / `fromEntries` are generic over the map's NATIVE key and value types

**Status**: Accepted. (Number 090: ADR-089 may be claimed by a concurrent branch.)

**Context**: ADR-086 made `keys` return `K[]`, but `values` and `entries` stayed typed `(obj: { String: AnyVal } | {}) => AnyVal[]` (ADR-086's remark that "`values` already returns `V[]`" was wrong — the stdlib signature returned `AnyVal[]`). So `{ UInt8: Float64 }.values()` was `AnyVal[]` (no arithmetic without a decode), and `entries` went through `lin_entries_any`, which STRINGIFIED integer keys (`[["3", 1.5]]`). `fromEntries` was `<T>([String, T][]) => { String: T }`, so an integer-keyed map could not round-trip.

The representation problem is the same as ADR-086's, but wider. A statically `V[]`-typed array must be in the layout codegen assumes for `V`: FLAT packed scalars for a numeric `V` (`Float64[]`, `UInt8[]`), a PACKED sealed-record array for a sealed record `V` (the repr pass seeds every `Point[]`-typed intrinsic result as `PackedSealedArray`, `repr.rs::type_seed`), a SumNode-backed layout for an unboxed sum type, and tagged slots otherwise. A tuple `[K, V]` (`FixedArray`) is always stored TAGGED (heterogeneous slots; `data/index.rs` never takes the flat shortcut for a FixedArray), so a `[K, V][]` is an array of boxed `TAG_ARRAY` pairs whose two slots are boxed `TaggedVal`s. A runtime bridge returning one boxed array (like `lin_values_any`) is correct only for the tagged cases; each other layout would need its own codegen path (as `lin_keys_flat` did for one case).

**Decision**:

1. **Written in Lin, not as new intrinsics.** `values`/`entries` are `<K, V>` wrappers built from `lin_keys(obj)` plus a per-key read `obj[k]`, appending to a `var out: V[]` / `[K, V][]` with an ordinary typed `push` (`val v: V = obj[k]` / `val pair: [K, V] = [k, obj[k]]`). After monomorphization (`values$UInt8_Float64`, …) the push is ordinary typed code, so the MakeArray/push sites pick the correct layout for every `V` — flat, packed-sealed, sum or tagged — with no new representation code in codegen or the runtime. The `V | Null` result of `obj[k]` is coerced to `V` (the key is known present), so a genuinely null-valued entry is KEPT (`{ String: Int32 | Null }` gives `[1, null]`), not dropped as a `!= null` narrowing would. Cost: one extra hash lookup per key versus a slot walk; `values`/`entries` were already O(n) allocating calls.
2. **Callback `entries`** is `<K, V>(obj: { K: V }, f: ([K, V]) => AnyVal): Null`, so `m.entries(([k, v]) => …)` destructures natively-typed `k`/`v`. For a typed-map receiver the monomorphizer deliberately does NOT native-specialize it (`object_entries_inline` gate in `monomorphize.rs`): the call stays on the imported `std_object_entries…` symbol so the lowering's existing ENTRIES INLINE slot walk (`lower_entries_inline`) still splices the callback in; its PAIR-ELIDE path coerces the raw key/value boxes to the destructured `K`/`V` types. When the inline gate declines (a non-inlinable callback, e.g. a closure returned by a call) the TYPE-ERASED generic body runs. That body indexes a `{ K: V }` map with a boxed key of unknown kind, so codegen dispatches a generic-keyed map read/write on the key's RUNTIME tag (`lin_map_get_tagged_key` / `lin_map_set_tagged_key`; an empty map with no storage yet — String, Int or Dense — re-commits to the kind of its first key, and a kind mismatch on a non-empty map is a runtime fault, never a dropped key) instead of assuming a String key — previously an int key box was read as a `LinString` and crashed. The pair it hands the callback is a tagged `FixedArray`, the layout a `[K, V]` always has.
3. **`fromEntries`** is `<K, V>(pairs: [K, V][]): { K: V }`, built on a `var result: { K: V }` (the resolver accepts a quantified key, ADR-086). `m.entries().fromEntries()` round-trips an integer-keyed map; ADR-085's expected-result seeding still pins `V` (and now `K`) from an annotation.
4. **Never the boxed fallback for array results.** The type-erased body of `keys`/`values`/`entries`/`fromEntries` returns a TAGGED `K[]`/`V[]`/map, which a flat-scalar or packed-record result type would misread (a `Float64[]` read back `0`). These four are therefore exempt from the per-generic specialization budget (`object_never_boxed`): every instantiation is native.
5. **Records and `AnyVal`**: `K = String`, `V = AnyVal`. A record's / `AnyVal`'s value reaches the body as a `String`-keyed COPY (the `Object → Map` coerce materializes it via `lin_to_map`) with boxed values; typing the elements as the union of a fixed record's field types would be wrong when that union collapses to one scalar (`{ "a": 1, "b": 2 }` → `Int32[]`, read FLAT from a tagged buffer). `AnyVal` is the sound choice and matches the previous behaviour. `collect_type_subs` (helpers.rs) binds `K := String, V := AnyVal` for an `Object`/`AnyVal` argument to a quantified-key `{ K: V }` param, so the call site reports `String[]` / `AnyVal[]` / `[String, AnyVal][]` instead of a leaked `?T9001[]`. Admission is RESTRICTED: `infer_call` accepts a record / `AnyVal` into a generic-keyed map param ONLY when the callee RESOLVES to the import binding of std/object's `keys`/`values`/`entries` — checked by the callee's binding slot (`object_map_reader_slots`, recorded at import), not its name, so a shadowing local generic named `values` or an alias (`val ks = keys`) is not admitted; only a direct call is (`callee_reads_object_as_map`). (A test-only `replace keys = …` mock (ADR-046) does not rebind the import slot, so the gate is unaffected; Lin has no namespace / qualified import form. Separately — and predating this ADR — a `replace` of a GENERIC export is not honoured once the call is monomorphized: the specialization is cloned from the origin body.) A bare empty `{}` literal is still accepted by any generic `{ K: V }` param, but it no longer seeds `K`/`V`: its substitution is deferred so the other arguments bind them (`f({}, 3)` gives `K = Int32`), `String`/`AnyVal` is only the fallback for a still-unbound parameter, and the literal is then re-typed AS the resolved map so it is allocated with the right key kind. Those wrappers only read, and their `K`/`V` occur in no other parameter. A user generic is rejected ("a record / AnyVal value is not a map"): it could bind `V` from another argument (`<K, V>(m: { K: V }, d: V)`) and read a field at the wrong type, or write into the throw-away copy. This NARROWS what ADR-086's compat arms admitted (previously any user generic accepted a record there), so no argument is newly admitted. Non-object arguments (`values(5)`, `entries("s")`, `values([1])`) are still rejected.
6. **Overloads of a generic** (`entries`/`entries`) needed two compiler fixes. (a) Map keys stay INVARIANT everywhere (`Map → Map` compat requires `k1 == k2`); overload applicability instead also tests a `Map` param INSTANTIATED from the argument types (`select_overload`), so `<K, V>(obj: { K: V })` is applicable to `{ UInt8: Float64 }` without relaxing compat globally (relaxing it let `{ UInt8: V }` flow into `{ String: V }` and crash). (b) Two overloads specialized at the same type args share a base name, so the specialization symbol collided and codegen bound one overload's call to the other's body. `native_spec_slot` (and the anon-layout `$L…` specializer) now append `__g<slot>` only on an ACTUAL collision — when the minted name is already taken by another generic's (or anon function's) specialization — so ordinary symbols stay stable and independent of slot numbering. This covers same-module overloads and an import (`values as ov`) next to a local `values`, which collide just the same. The boxed fallback calls the per-overload imported symbol, which already carries an overload suffix.

**Consequences**: `{ UInt8: Float64 }.values() : Float64[]`, `.entries() : [UInt8, Float64][]` with native integer keys (re-index and arithmetic work), `{ String: Point }.values() : Point[]` (packed), and `entries().fromEntries()` round-trips. Records/`AnyVal` give `AnyVal[]` / `[String, AnyVal][]` as before (but only through the std/object wrappers — a user generic `{ K: V }` param now rejects a record). The runtime `lin_values_any` / `lin_entries_any` bridges were removed (no remaining callers); `merge`/`pick`/`omit`/`mapValues` are unchanged (still `lin_keys_any` over `{ String: T }`).

**Related**: ADR-086 (`keys`), ADR-085 (expected-result seeding), ADR-074 (overloads), ADR-055 (typed maps), ADR-088 (records are not maps).

## ADR-091: Implicit numeric widening is materialised at every value position; same-width arithmetic keeps its width

**Status**: Accepted.

**Context**: Spec §21 (and summary rule 26) says numeric widening "is applied everywhere (operators, calls, returns, assignments)". The checker accepted those widenings, but several positions never emitted the physical conversion (zext/sext/fpext), producing invalid LLVM or wrong values:

1. **Lambda returns.** `pairs.sort(([a, x], [b, y]) => y - x)` with `x, y: UInt8`: the comparator's declared return is `Int32`, the body is `UInt8`. The checker recorded the lambda's return as the body type (`UInt8`), and the closure-return coercion in `lower_function_expr_with_id` checked int↔float and float-width changes but not **int-width** changes, so codegen boxed an `i8` via `lin_box_int32(i32)` ("Call parameter type does not match function signature").
2. **Signed narrow ints in tagged payloads.** `tagged_payload_i64` (record fields and other inline `TaggedVal` stores) ZERO-extended `Int8`/`Int16`, while the tag is `TAG_INT32` and the runtime stores that payload sign-extended (`lin_box_int32`). So `{ "b": s }` with `s: Int8 = -100` printed `156`.
3. **Unsigned array indexes.** Every array get/set path sign-extended the index, so `arr[b]` with `b: UInt8 = 200` indexed `-56` (out of bounds). A boxed index went through `lin_unbox_int32`, which truncated a `UInt32` index of 2^31 or more.

**Decision**:

- `infer_function_with_hints`: when the expected return is a concrete numeric type and the body is a *different* numeric type compatible with it, record the **expected** type as the lambda's return. `lower_function_expr_with_id` adds `int_width_repr_differs` to its return-coercion predicate, so the return emits a `Coerce` (zext for an unsigned source, sext for a signed one, as `compile_ir_coerce` already does).
- `tagged_payload_i64` sign-extends signed ints and zero-extends unsigned ones, matching `box_value` and `flat_union_scalar_value`.
- New `Codegen::array_index_to_i64(key, key_ty)` is the array twin of the integer-map `int_map_key_to_i64` (ADR-092): it zero-extends unsigned indexes, sign-extends signed ones, and unboxes a boxed index as `Int64`. It is used by the array get path, the `Array`/`FixedArray`/union `IndexSet` paths and `ArraySetDyn`. The fused `SealedArrayFieldGet`/`BoxedArrayFieldGet` dispatch pre-widens an unsigned index the same way.

**Same-width arithmetic is unchanged (deliberate).** Two operands of the *same* type compute at that type (§21 "Caution"), so `y - x` on `UInt8` with `x = 5, y = 1` is `252`, even when the result then widens into an `Int32` slot. The spec already documents that narrow arithmetic does not auto-widen from its context, so retyping `UInt - UInt` to a signed type is a language change, not a bug fix, and is out of scope here. The recommended idiom is to widen the operands first (`val dy: Int32 = y`). A future lint could flag unsigned subtraction whose result flows into a signed slot.

**Consequences**: a lambda's recorded return type can now be wider than its body type. This only happens when the expected return is a concrete numeric type, never a generic `U` (the generic-return arm still records the body type, so call sites can bind `U`). Function-typed `val`/`var` **annotations are out of scope** here: a literal whose own signature differs from its binding's annotation keeps master's behaviour (several such shapes crash codegen on master and are tracked separately). Regression tests: `test_lambda_return_widens_unsigned_to_expected_int32`, `test_numeric_widening_at_every_value_position`, `test_signed_narrow_int_record_field_keeps_sign`, `test_unsigned_array_index_zero_extends`, `test_map_index_is_nullable_for_every_key_type`.

## ADR-092: Computed object keys `{ [expr]: v }` take their key type from the key expression; object-literal entries apply in source order

**Status**: Accepted.

**Context**: Computed keys were first supported by always inferring the literal as `{ String: V }` and inserting each entry with `lin_map_set`. That made integer-keyed maps (§5.1.1) unreachable from a computed key: `nums.reduce(empty, (acc, id) => { ...acc, [id]: … })` with an `{ Int32: Int32 }` seed failed with "expected { String: Int32 }". Several related holes: a computed key checked against a fixed record type, and keys of any other shape (`["a", "b"]:`, interpolated strings), were silently dropped; a spread of a typed map without computed keys (`{ ...a, ...b }`) typed as the record `{}` and merged blindly (an `{ Int32: V }` + `{ Int64: V }` pair aborted at runtime); an unannotated key parameter defaulted to String and inserted a garbage key; unsigned integer keys were sign-extended (`200: UInt8` became key `-56`); and object-literal entries were applied as "all spreads, then all static fields, then all computed fields" regardless of source position, contradicting §3.3's left-to-right rule.

**Decision**:
1. A literal with a computed key — or a spread of a typed map `{ K: V }` — is an index-signature map, never a record.
2. With an expected `Map` type, each computed key is checked against its `K`, values against `V`, spreads against `{ K: V }` (static integer keys, computed keys and spreads are all accepted for an integer `K`; a string-literal key in an integer map is an error).
3. Without one, `K` is inferred (`infer_computed_map_key_type`) from the keys and spread sources: all string-typed (string keys, record/`AnyVal`/other non-map spreads, `{ String: V }` spreads) → `String`. All integer-typed → if there is an integer-keyed spread, every spread map must have the SAME key type, which is `K`, and every other key must be assignable to it; otherwise `K` is the `widen_numeric` join of the keys' integer types (error if that is not an integer type), or `Int32` for literals alone (`Int64` if a literal does not fit). A quantified generic `<K>` key is kept as-is. Every integer-LITERAL key is range-checked against the final `K`'s width and signedness (`check_int_literal_fits`; `compat` alone accepts any literal, which would truncate `300` into a `UInt8` map); a literal-only `{ 1: v, 3000000000: w }` infers `Int64`. Mixing string and integer keys, any other key type (Float, Boolean, records, `AnyVal`, …), and an unresolved inference variable (ask for an annotation) are errors — the domain `resolve.rs` enforces for written `{ K: V }` types.
   Spread sources (`map_spread_contribution`) contribute soundly: a map its `K`/`V`; a record (incl. a non-generic named record) String keys and the join of its field types; a union each member's contribution (`null` members contribute nothing); a dynamic `AnyVal` or a source with statically unknown fields (a generic `T`) String keys and an `AnyVal` value type (V becomes `AnyVal`); an unresolved inference variable is an annotation error; and the EMPTY record type `{}` (an unannotated `{}`-seeded `reduce` accumulator) is String-keyed only by default — beside integer keys it is an annotation error, since its runtime key kind is unknown (`(acc: { Int32: V }, x) => …` types the `{}` seed via the seed-from-callback-annotation inference).
4. **Source order.** `TypedExpr::MakeObject` and `Instruction::MakeObject` carry `order: Vec<ObjEntry>` (`Field(i)` / `Spread(i)` / `Computed(i)` into the existing vectors). The checker records it for every user literal (maps and records); lowering evaluates the entries in that order and codegen inserts/merges in that order (both the `Type::Map` path and the boxed-record path), so a later entry overrides an earlier one and keeps the first key position (`lin_map_set` semantics). An empty `order` — synthesized literals, old caches — means the legacy spreads → fields → computed order (`default_obj_entry_order`). Sealed (packed) records never have spreads or computed keys, so they are unaffected. `CACHE_FORMAT_VERSION` was bumped (bincode is not self-describing).
5. **Integer keys.** All int-map key widening goes through `int_map_key_to_i64(key, key_ty)`: zero-extend an unsigned key, sign-extend a signed one — used by computed-key inserts, `m[k] = v`, and every `m[k]` read path (`lin_map_get_int`), so writes and reads agree. Runtime display / JSON / thread-transfer of a dense (`UInt*`-keyed, `KEY_KIND_DENSE`) map now read its order array as integer keys (they previously treated them as string pointers and crashed; zero-extension made dense maps the common case for unsigned keys).
6. Any key that is not a quoted string / integer literal / single-expression `[expr]`, and a computed key checked against a record type with a REQUIRED field, is a compile-time error rather than being dropped. Against `{}` or an all-optional record the literal defers to inference + structural compatibility (a map is not assignable to a record type, so this is the ordinary type-mismatch error). Against a union, a literal with any non-string key is checked against the union's single Map variant, never directed at a record variant. Under an expected map type a spread is checked against `{ K: V } | Null` (a null spread is a no-op).
7. Runtime guards for statically-imprecise spreads (`copy_map_entry`, shared by `lin_map_merge` and rest destructuring's `lin_map_copy_except`): a generic `T` / `AnyVal` spread is String-keyed in the type, so if it is an integer-keyed map at runtime its keys are converted to their decimal strings (lossless, signed or unsigned per the source map) instead of reinterpreting key bits as `LinString*`. The reverse — a String-keyed source into an int-keyed destination — is a RUNTIME FAULT (`runtime_fault`, so an `Error` at an `async` boundary), never a conversion: a string→int conversion would need the destination's key width/signedness and range checks (`"18446744073709551615"` must not wrap onto key -1), and no well-typed program reaches it (a String-keyed spread beside integer keys is a type error). `LinMap` carries `key_unsigned` (codegen ORs `KEY_FLAG_UNSIGNED` into `lin_map_alloc`'s `key_kind` when `is_unsigned_map_key`, which mirrors `is_int_map_key` over unions) so display / JSON / key strings / merges format unsigned keys as `u64`, and `lin_map_keys` / `lin_map_entries` box them as `TAG_UINT64`. Computed-key VALUES get the same sealed-record → boxed materialization as static field values.
8. **Spread values are copied verbatim** — `lin_map_merge` copies each tagged value with no per-value conversion — so a spread is sound only if its values already have `V`'s exact representation (`spread_value_fits`: equal types, a literal singleton of its base type, a member of a union `V`, or `V = AnyVal`). Compatibility is NOT enough: an `Int32` value read back from an `{ String: Int64 }` slot is the wrong number (`-1` → `4294967295`). Under an expected `{ K: V }`, `check_map_spread` checks an inline object literal against the map itself; any other source is checked speculatively against `{ K: V } | Null` (so the expected type reaches e.g. the literals in an `if … else null`; a `{ K: V } | Null` target also pushes into an explicit `else null`) and falls back to inference, and the resulting source type (looking through a checker `Coerce`) must fit (`map_spread_source_problem`): a map with key `K` and fitting values, `Null`, for String keys a non-empty record whose fields all fit, or a union of fitting members. An open `{}` record, a generic `T`, `AnyVal`, or a value of an ANONYMOUS (unsealed) record type — which width subtyping lets carry extra runtime fields that a verbatim merge would copy — fits only `{ String: AnyVal }` (inferred path: contributes `AnyVal`); a sealed (named) record, or a record literal / `if`-of-literals source (`is_exact_record_source`), has exactly its declared fields. In the inferred path every spread's individual value types (a record's fields are no longer pre-joined) must fit the final `V`, else an error; an empty-record spread contributes `AnyVal`. Rejecting rather than converting keeps the runtime merge a single verbatim copy; a per-value conversion merge is a possible future extension.

**Consequences**: integer-keyed frequency/index maps can be built functionally (`reduce` + spread + computed key; see `examples/computed-keys`). `{ "a": 1, ...o }` now yields `o`'s `a` (it previously kept the explicit field) — the spec's documented semantics, and what the checker's inferred type already said. Programs that previously compiled a non-String computed key, a mixed-kind spread or an unannotated key now get the right map or a diagnostic. No stdlib/example code relied on the old behaviour.

## ADR-094: A `val` function literal is checked against its function-type annotation

**Status**: Accepted.

**Context**: `val f: (Int32) => Int32 = <literal>` was checked with plain `infer_function`, ignoring the annotation, while the binding and every call site were typed BY the annotation. Whenever the literal's own signature differed (unannotated params, a different declared param/return width, fewer/more params, a union/`AnyVal` return, ...) callers and the emitted function disagreed: codegen panics ("Found PointerValue"), LLVM "Call parameter type does not match", wrong argument counts, or silent wrong values (`(UInt8): UInt8` under `(UInt8) => Int32` printed -56). `var` worked because it checks the literal against the annotation and calls go through the boxed closure ABI. Two earlier attempts (an AST-rewriting adapter; a boundary-only variant) were reverted for regressions (lost TCO, `Number` params, defaulted params).

**Decision**: no AST synthesis and no change to what the binding's type is — it stays the annotation.
1. `forward_declare_functions_in` registers a `val` whose annotation is a written-out function type with the ANNOTATION's signature (so self-recursive/mutual calls in the body see it).
2. `check_stmt` passes the annotation's `(params, ret)` to `infer_function` (`expected_sig`). Unannotated literal params take the annotated types; an unannotated return is checked against the annotated one (as if written); a bare `Number` param under a numeric annotated param takes it.
3. The emitted function takes EXACTLY the annotated signature. Where the literal declares a different (wider) parameter type, the function gets an ABI parameter of the annotated type plus a leading typed-IR `val` binding the literal's parameter from it (the ordinary slot-store coercion does the widening/boxing); the function's `ret_type` is the annotated return and lowering's existing return coercion bridges the body (integer width changes now also coerce on return: `int_width_repr_differs`). Calls, TCO, default-fill adapters and exports are untouched because the ABI is the binding's type.
4. A literal with FEWER params than the annotation gains unused trailing ABI params (arity-width subtyping, as `var`); a literal with defaults must declare all annotated params.
5. The opaque `Function` annotation is decided from SYNTAX: only the bare name `Function`. A written `(AnyVal) => AnyVal` / `() => AnyVal`, or an alias of one (`type Handler = (AnyVal) => AnyVal`), is an ordinary signature with a definite arity and convention. `Function` carries no signature: when the literal's type is fully determined (all params annotated) the binding takes that type; a literal with unannotated params keeps the opaque `Function` binding (so `val id: Function = (x) => x` stays callable at any type, as before).
6. Clean type errors (never a crash): literal return not assignable to the annotated return; literal param type that does not accept the annotated one (`String` vs `Int32`, a narrower `UInt8` for `Int32`); more literal params than annotated; a defaulted param whose type differs from the annotated one; a generic literal under a concrete annotation; a function-typed literal param that is not semantically equal to the annotated param (nothing adapts one function value to another signature).

**Consequences**: everything master handled with equal signatures compiles to the same IR (no preamble, no padding, no return coercion is introduced when types are equal). The cases above that crashed or miscomputed now work or are rejected. Not supported (clean error): a literal needing MORE parameters than the annotation — including extra DEFAULTED params, e.g. `(x, y = 1)` under a 1-param annotation, which also failed on master (not a regression); defaulted params under a differing type; generic literals under concrete annotations; function-typed params that differ from the annotation (master accepted some by luck, e.g. `(g: (Int32) => Int64)` under `((Int32) => Int32)`). The new return-path integer widening (`int_width_repr_differs`) is gated to strict widening: any narrowing/equal-width case previously produced invalid LLVM, so no working path changes.

## ADR-093: No implicit `AnyVal` -> concrete coercion inside maps and arrays

**Status**: Accepted.

**Context**: Issue #30. `{ String: AnyVal }` was assignable to `{ String: Int64 }` (and `AnyVal[]` to `Int64[]`) because the `Map`/`Array` covariance arms recursed into the lenient top-level `AnyVal -> concrete` rule. Assignment does not convert a container's contents, so the values were read back in the wrong representation (a string pointer as an `Int64`, a boxed value as a flat scalar). ADR-055 already rejects `AnyVal -> { String: T }`; this closes the same hole one level down.

**Decision**: `is_compatible_env` rejects a `Map` value type or `Array` element type of exactly `AnyVal` flowing into a concrete (non-TypeVar) target value/element type. This applies to the trusted stdlib too, since the mismatch is a memory/representation hazard. The diagnostic points to `fromJson` or per-value narrowing. The check unfolds `Named` aliases and union variants: it fires when the source element/value/field type is or contains `AnyVal` and the target contains neither `AnyVal` nor a generic TypeVar (so `AnyVal[] -> (AnyVal | Null)[]` stays legal while `(AnyVal | Null)[] -> (Int64 | Null)[]` is rejected). It covers `Array`, `FixedArray` (both arms), `Map` values and record (`Object`) fields. Generic targets (`<T>(m: { String: T })`) and the sink direction `{ K: Concrete } -> { K: AnyVal }` / `T[] -> AnyVal[]` are unchanged. The scalar top-level `AnyVal -> Int64` rule is unchanged (a single value is converted at the boundary; a container's contents are not).

**Consequences**: No stdlib, example or test code relied on the old behaviour. Maps and arrays are mutable reference values, so the permitted covariant direction (`{ K: Int64 } -> { K: AnyVal }`) can in principle observe a write of a non-`Int64` through the `AnyVal` alias; that is a separate, pre-existing issue and is not addressed here.

**Related**: ADR-032, ADR-055, ADR-058.

## ADR-095: Recursive nullable records (`Tree | Null`) have ONE runtime representation: a raw sealed pointer or null

**Status**: Accepted (issue #64). Extends ADR-067 (NullableRecord) and ADR-064 (SumNode).

**Context.** A self-recursive record `type Tree = { "v": Int32, "l": Tree | Null }` stores its child in a
field typed `Union([Named("Tree"), Null])` (the `Named` is the cycle-breaking opaque reference). Because
the `Named` hides the record's fields, the recursive form was seeded `Packed(NullableRecord { fields: {} })`
by the repr pass while every other gate (`nullable_sealed_record`, the field-read fast path, literal
construction against a `T | Null` target, boxing, `==`, array stores) only recognised the resolved form
`Union([Object{sealed}, Null])`. The two forms are physically the SAME value (a raw `*sealed T` or null),
but code paths disagreed on what that value was: a literal into `Tree | Null` was built unsealed with an
empty child (`"l": {}`), a struct temp whose static type was widened to `Tree | Null` was read as a boxed
`TaggedVal*` by `print` / `==` / array stores (garbage, crash at exit), typed-map `==` compared pointers,
and a SUM type with an `E | Null` child (or any `P | Null` field) put a `*SumNode`/boxed value in a slot
the SumNode descriptor treated as a nullable sealed record (segfault).

**Decision (the rule).**
1. A value of type `R | Null` (R a sealed record, either resolved or via a self-recursive `Named`) is
   physically a RAW nullable pointer to R's sealed struct (null = `Null`), never a `TaggedVal*`. A struct
   temp whose repr is `PackedStruct` but whose static type was widened to `R | Null` is the same value.
   It is boxed (`TAG_RECORD` / `TAG_NULL`, via `box_nullable_record`) at every dynamic boundary: Coerce to
   Json/union, tagged `==`, and stores into a union-typed array slot (`push_raw_nullable_record`).
2. A recursive child READ is unrolled one level in the checker (`unroll_named_nullable_record`): reading
   `t["l"]` yields `Union([<Tree body>, Null])` (the body's own `l` stays `Named`), so reads of the
   recursive form take exactly the same gates as a non-recursive `Trip | Null`. The raw-pointer chain
   `t["l"]["l"]["v"]` takes the null-guarded offset path (`is_raw_nullable_ptr_expr`).
3. An object literal checked against `R | Null` is directed against `R` itself and built sealed
   (`R` is resolved through the cycle-safe `expand_alias_record`, since a recursive alias' stored body is
   the `Named` sentinel).
4. A SumNode (ADR-064) variant may NOT carry a nullable-record field, nor a nullable self-reference
   (`E | Null`, `E` the sum itself): `sum_type_discriminant` rejects it and the sum uses the boxed union
   representation (correct, slower). *(Lifted for nullable SUM children by ADR-100: an `E | Null` child that names the sum itself is now an inline nullable `*SumNode` slot. Lifted entirely by ADR-101: a nullable record field, including a variant record's own `B | Null`, is an inline nullable sealed-record slot.)*
5. Typed-map `==` goes through `lin_map_eq` (it used to fall into the raw pointer-compare arm).

**Boundary addendum (#172, #187, #191, #192).** Every crossing between the raw form and a `TaggedVal*` converts, keyed on the proven repr (not the type, which is identical for both): `toString`/`print`/interpolation box a raw value first; a `(R | Null)[]` element read PROJECTS the box to a fresh +1 raw struct (repr `NullableRecord` seeded on the `Index`); the boxed closure-ABI wrapper projects `R | Null` params and boxes an `R | Null` return (fixes `async` results and `filter`/`find` predicates); map stores/literals and typed-array stores box a raw value (the slots are `TaggedVal`s). A `match` over `R | Null` whose arms are `is Null` / `is R` / catch-all stays unboxed and tests the pointer (no per-step box, no `MatchesSchema` walk, so a recursive `Node | Null` traversal is O(n)). Known gaps: dropping a very deep (>~30k) recursive list overflows the native stack in the recursive release; the generic boxed `filter` leaks per kept element (any boxed element, not specific to this ADR).

**Not done / follow-ups.** Nullable `*SumNode` children (`E | Null` staying unboxed; staged in ADR-098); every
destructuring pattern that binds a recursive child unrolls it as the matching read does (object fields,
#538/#549; array-pattern elements, #563); an object pattern
`is { "c": null }` matches a record whose `c` is non-null (separate pattern-semantics question).

## ADR-096: Integer arithmetic widens to the expected type before computing (contextual widening)

**Status**: Accepted (issue #77). Supersedes the "same-width arithmetic is unchanged" paragraph of ADR-091 for the case where an expected wider integer type exists, and removes the #56/#37 unsigned-subtraction warning.

**Context.** Spec §21 computes narrow arithmetic at the operands' width and widens only the result, so a sort comparator `([a, x], [b, y]) => y - x` over `UInt8` values returning `Int32` computed `1 - 5 = 252` and silently sorted wrong. #56 added a warning; the issue asked for it to just work.

**Decision.** When an integer arithmetic expression (`+ - * / %`; unary `-` lowers to `0 - x`) is checked against an expected integer type, every arithmetic node in it whose operands all widen losslessly into that type (same signedness and no narrower, or unsigned into a strictly wider signed type) is computed IN the expected type: its operands are widened first. The target propagates down through nested arithmetic, block tails, `if` branches and `match` arm bodies, and through a root that already has the target type (`val t: Int64 = 153 * month + day`, `month: UInt8`) or an even wider mixed-signedness type (`val d: Int32 = x32 + (a - b)`, whose bottom-up type is `Int64`). A narrow expected type, or no expected type, keeps wrapping semantics. Non-arithmetic operands (calls, field reads, shifts, bitwise ops) are widened as values, not recomputed.

**Mechanism.** The checker still infers bottom-up, then rewrites the typed tree (`Checker::widen_arith_to`, `checker/ops.rs`): operands are rewritten recursively first, then, if all fit the target, the node gets `result_type = target` with `Coerce` on its operands (integer literals are retyped). It runs at four "checked against" sites: `check_expr` (BEFORE its compatibility check, so a wider bottom-up root type does not error), a function's declared return, a lambda's expected return, and call arguments against concrete integer params (`call.rs`). Generic bodies are re-widened after monomorphization (see Generics below). Lowering/codegen needed no change, and overload resolution is unaffected (selection happens before the rewrite).

**Explicit numeric casts keep their semantics.** Arguments to the std/number cast functions (`toInt8`..`toInt64`, `toUInt8`..`toUInt64`, `toFloat32/64`) are never widened, however wide their parameter: a cast asks for the value of its argument at the argument's own width (`toUInt64(a - b)` over `UInt8` stays `253`, as does `toInt64`/`toFloat64`). The checker identifies them by resolved import origin (`std/number` + export name), not by width. For a cast argument that is still a generic `Number`-var expression, the checker pins it with an identity `Coerce` (`from == to`) which the monomorphizer reads as "leave narrow". User functions get no such exemption: `(d: Int64): Int32 => ...` called with `a - b` (`UInt8`) computes `-3`.

**Generics.** Widening is re-applied after monomorphization in four places: call ARGUMENTS against concrete integer params, a function's body against a concrete (non-generic-var) integer return type, the value of an ANNOTATED `val`/`var` whose written type is a concrete integer type (issue #83; `TypedStmt::Val/Var` carry an `annotated` flag, and a binding annotated with a generic var is skipped), the value of a reassignment `e = x - y` to a var whose type was concrete, record/array literal entries written against a concrete annotation, and `IndexSet` values into arrays/maps with a concrete element type. `annotated` is set at CHECK time only when the written annotation is TypeVar-free, so repeated substitution passes cannot re-trigger it. Not covered (still narrow in generic bodies): fields reached through nested `if`/`match`/block values of a record literal, map-literal entries, and spread entries. An unannotated binding and a `Number`-var return (both re-synced from the body, ADR-014) are NOT re-widened and keep narrow semantics. std/number cast arguments stay pinned narrow (`val d: Int64 = toInt64(x - y)` is `253`). Because the re-widening is exact there is nothing to warn about, so the monomorphizer's lack of a diagnostics channel no longer matters.

**Consistency on fall-through.** `widen_go` builds each `if`/`match`/arithmetic rewrite from clones and commits it only if every part fits the target; otherwise the original node is returned unchanged (never rewritten children under the old `result_type`). Example: `takes32((x - y) + z)` with `x, y: UInt8`, `z: UInt32` cannot widen into `Int32` (`UInt32` does not fit) and is left as written.

**Consequences.** The `warn_unsigned_sub_widened` warning is deleted: after the above, every concrete path that previously flagged an unsigned subtraction reaching a signed slot now widens; generic bodies are now widened too (see Generics). `val c: UInt8 = a - b` and `val x = a - b` still wrap. An integer literal out of range for a narrow operand (`a - 300`) is still rejected during inference. `CACHE_FORMAT_VERSION` is bumped (cached typed modules carry the old semantics). The existing stdlib and example suites run unchanged.


## ADR-097: Stream sources defer open errors; `collect` is overloaded on the element type

**Status**: Accepted. Refines ADR-047/ADR-051/ADR-074. (GitHub issue #76.)

**Context**: `readStream` was typed `Stream<UInt8[]> | Error` although every doc example chained `.lines()`/`.reduce()` directly and matched `Error` only at the terminal. The runtime already behaved the documented way (a failed `lin_fs_open` returns an Error object that every adapter latches via `stream_arg_error` and every terminal returns as its `| Error` arm); only the checker signature disagreed, so `readStream(f).lines()` was rejected. `collect` was a byte drain only, with no way to gather typed items.

**Decision**:
1. `lin_fs_open` (hence `readStream`/`openRead`) is typed as a bare `Stream<UInt8[]>`. The open failure is deferred to the terminal op, consistent with a mid-stream read fault ("errors thread in-band"). The other sources (`tcpStream`, `stdoutStream`, `stdinStream`) were already typed infallible.
2. `std/stream.collect` is an **overload set** (ADR-074): `(Stream<UInt8[]>) -> UInt8[] | Error` concatenates byte chunks (unchanged behaviour for every existing byte caller), and `<T>(Stream<T>) -> T[] | Error` gathers items. The byte overload is more specific, so it wins for byte streams. Consequence: `lines().collect()` now yields `String[]` rather than the previous (accidental) byte-concatenation of the lines; use `readText` for concatenated text.
3. Supporting fixes: the monomorphizer now skips native specialisation for a stream-receiver call only when the callee is a `std/iter` combinator (it previously skipped any generic, so a user `<T>(s: Stream<T>)` function silently evaluated to `null`); and element-preserving stream adapters (`filter`/`take`/`drop`/`takeWhile`/`dropWhile`/`dedup`/`intersperse`) take their element type from the receiver so overload selection downstream is not ambiguous.
4. Overload-resolution refinements (review follow-ups): a `Stream` argument whose element is a wildcard or contains an unresolved type variable (opaque `(s: Stream)`, `pairwise`, `intersperse`) takes the generic `collect<T>` rather than the byte overload, so the byte overload applies only to a genuine `Stream<UInt8[]>`; `intersperse`/`pairwise` type their element as dynamic, `sliding` as `T[]`; a parameter with a type variable ranks below a concrete one only when the concrete type is assignable to it; and the "fall back to the first overload" rule applies only when an argument failed to infer because a stream was already consumed. `is Error` on a bare stream narrows the binding to the Error shape.

## ADR-098: Nullable sum-type children (`E | Null`, issue #87) — groundwork and revised staging

**Status**: Accepted (stage 0 of issue #87). Extends ADR-064 (SumNode) and ADR-095 (rule 4).

**Context.** A recursive sum whose variant children are nullable (`type Add = { "k": "add", "l": Expr | Null, … }`, `type Expr = Num | Add`) is rejected by `sum_type_discriminant` (ADR-095 rule 4) and runs on the boxed-union representation. On a depth-22 tree (`benchmarks/sum_nullable_child.lin`) that is ~10x the time and ~8x the memory of the same tree with non-nullable children (unboxed `SumNode`). The issue's plan was: (1) allow a nullable `*SumNode` child slot and box the child at each read, (2) add a value-level `Layout::NullableSumNode`, (3) lift rule 4. Writing the stage-1 tests first turned up three bugs on the existing paths and two facts that change the plan.

**Decision (this change).**
1. An object literal checked against `E | Null`, where `E` is a union (a recursive alias `Named(E)` or an un-flattened nested union), is checked against the flattened `variants | Null`, so the discriminant selects the variant. Before, `{ "k": "add", "l": { "k": "num", "v": 5 }, "r": null }` was a type error ("not assignable to any of `Expr`, `Null`") and nullable sum children could only be built through a function call.
2. A self tail call whose argument is a BORROWED packed-pointer child read (a `*SumNode` recursive child `e["x"]`, or a nullable-record child `t["c"]`) now retains it before the jump (`FuncBuilder::retain_borrowed_tail_args`). The TCO back-edge stores each arg into a loop-owned param slot and releases the previous slot value on the next iteration; the borrowed child carried no reference of its own, so the walk `depth(e["x"], acc + 1)` freed each child while its parent still pointed at it (heap-use-after-free, then a double free — a segfault within a few thousand iterations). This affected plain recursive records (ADR-095) and non-nullable sums (ADR-064) alike. Borrowedness is tracked as instructions are emitted (`FuncBuilder::note_borrowed`): a packed-pointer `FieldGet` result (SumNode, nullable record, sealed record) is borrowed, and so is a `Copy`/`Coerce` of one and a `Phi` whose incomings are all borrowed or `null`, which covers `val c = t["c"]` and `if left then e["l"] else e["r"]`. Each OCCURRENCE in the arg list gets its own reference, because `w(c, c, n + 1)` puts the value into two slots and each slot is released once.
4. The per-sum projector (`lin_sumproj_*`, boxed to SumNode) tag-dispatches a recursive child through `sumnode_project_from_boxed`. A sum literal built boxed whose child is a still-packed node (`TAG_SUMNODE`, e.g. `{ "k": "two", "l": acc, … }` as a tail-call arg) was unboxed and read as a map (heap-buffer-overflow).
3. The boxed-union `match` discriminator (`scrut["k"] == "num"`, `emit_discriminator`) registers its fetched field (an owned box per `index_result_convention`) and its boxed literal shell. Both leaked, 32 bytes per arm test, on every boxed discriminated-union match.

**Findings that revise the plan.**
- *A slot-only stage is not viable.* A boxed `sum | Null` value must hold a MATERIALIZED map: every boxed read boundary turns `TAG_SUMNODE` into `TAG_MAP` (`sumnode_box_readback_to_object_box`) because boxed consumers (the discriminator above, `toString`, `==`) read it as a map. Boxing a nullable child at each read therefore materializes its whole subtree, making a tree walk O(n·depth) — a regression against today's boxed path. The value-level layout must land before (or with) the slot.
- *`Named(X) | Null` inside a sum variant is ambiguous.* `X` may be the sum itself (`Expr | Null` in `Add`) or a variant's own record alias (`type B = { "k": "b", "c": B | Null }`, `type E = A | B`): the two expand to the same structure and differ only in the alias names. The `Type::Union` carries no name, and `Object::name` is display-only and erased by some rewrites, so the sum gate cannot use it. Stage 2 must make the distinction in the checker, where the alias env is available (e.g. leave a variant record unsealed, or record the sum's identity, when the cycle reference is to a union alias). `test_sum_nullable_children_record_cycle_and_nested_union_field` pins the `B` shape.
- *The CI ASan job does not see heap misuse in generated code.* The ASan leg links a `lin-runtime` built with its default `mimalloc-allocator` feature, so heap allocations bypass the ASan allocator, and clang does not instrument functions of a `.ll` input that lack the `sanitize_address` attribute. Bug 2 above passes that job. Building the ASan runtime with `--no-default-features` and adding `sanitize_address` to every `define` in the `.ll` reports it as a heap-use-after-free.

**Revised staging.**
1. (Done: ADR-099.) `Layout::NullableSumNode { sum_ty }`: a value of type `S | Null` (`S` an eligible sum) is a raw `*SumNode` or null, mirroring `NullableRecord` (ADR-067/095): repr seed, oracle/verify/join arms, RC through `is_packed_pointer`, Coerce arms (identity with `SumNode`, box via materialize or `TAG_NULL`, project from boxed), match lowering (null check, then the tag switch), `==`, containers, and the closure-return ABI bridge. Valid on its own for map reads and `S | Null` params of today's non-nullable sums, which currently materialize.
2. (Done: ADR-100.) The nullable child slot: lift rule 4 for `E | Null` self-children once the checker distinguishes the two `Named(X) | Null` cases. The slot is a `KIND_SUMNODE` entry (the runtime drop and freeze walks are already null-safe); construct stores null or a +1 node; a read is a borrowed `NullableSumNode` load; the materializer and projector gain a null arm.
3. (Done: ADR-101.) `P | Null` nullable record fields inside a variant, a variant's own nullable alias (a nullable record slot, told apart from a sum child by the record-alias registry), un-narrowed field reads, remove rule 4, docs.

**Consequences.** No representation changes yet. `benchmarks/sum_nullable_child.lin` is added as the baseline.

## ADR-099: `S | Null` (a sum plus Null) is a raw nullable `*SumNode` — `Layout::NullableSumNode`

**Status**: Accepted (stage 1 of issue #87). Implements step 1 of ADR-098's revised staging. Extends ADR-064 (SumNode) and mirrors ADR-067/095 (NullableRecord).

**Context.** A value of type `S | Null`, where `S` is an eligible sum type (an `Expr | Null` parameter, a `{ String: Expr }` map read, a `pick(): Expr | Null` result), was a boxed union. Every `*SumNode` flowing into such a slot was MATERIALIZED into a boxed map of its whole subtree, and every read back into `S` was re-projected. A recursive walk `sumOpt(e["l"])` over an `Expr | Null` parameter therefore did O(n · depth) work and allocation: a depth-14 tree summed 5 times took 2.3 s and 1.0 GB.

**Decision.**
1. `Type::nullable_sum(ty)` (lin-check) recognises exactly "an eligible sum `S` plus `Null`", in the flattened form the checker produces (`Union([V1, …, Vn, Null])`) or nested (`Union([S, Null])`), and returns `S`. Such a value is physically a raw `*SumNode` or null — the TYPE determines the representation, like a NullableRecord. `repr` seeds EVERY `S | Null` temp `Packed(Layout::NullableSumNode { sum_ty })`, including the otherwise-unseeded carry defs (`Phi` / `Copy` / `Bind`), so an `if b then e else null` merge whose only seeded member is a non-null `*SumNode` cannot fold to a SumNode that a null reaches. A carry edge between an `S` temp and an `S | Null` temp (a phi incoming, a copy, a self-tail-call arg) is NOT unified — both are the same raw pointer, so codegen needs no conversion, but the `S` producer (a SumNode `MakeObject` decide site) keeps its own SumNode class. `verify` asserts that every defined `S | Null` temp is a NullableSumNode; codegen still accepts a NullableSumNode where it reads a non-null `S` (field reads, `SumTagEq` null-guards it).
2. **Same pointer, no conversion** (`type_repr_differs` false; codegen Coerce is the identity) between `S | Null`, `S`, another `S | Null` / sum with the SAME tag assignment (`Type::same_sum_tags`: different recursive expansions of one sum agree, a sub-union such as `Num | Neg` of `Num | Neg | Add` does not — variant tags are positional), `Null` (null pointer; `lin_box_null` is the null pointer too) and the recursive `Named` alias. Everything else converts: into `S | Null` a boxed / Json / variant-record source is PROJECTED (`project_nullable_sumnode`: `TAG_NULL` → null, else `sumnode_project_from_boxed`, a fresh +1); out of it, a Json / union / generic destination gets `box_nullable_sumnode` (the null box, or a fresh materialized `TAG_MAP` box), a variant record `sumnode_project_to_sealed`, an unsealed object a fresh materialized map.
3. **Ownership** is the concrete-rc model (`Retain`), not the boxed-union model: `S | Null` is excluded from `is_union_ty` (lowerer) and from codegen's `is_union_type`, and included in `is_concrete_rc_ty`, `needs_owning`, `ty_is_concrete_rc` and `is_packed_child_ty`. Retain is `lin_rc_retain` and release `lin_sumnode_release`, both null-safe. A read of an `S | Null` slot retains; a narrowed read (`S`, a variant, `Null`) re-types the same pointer (retain) or registers a fresh projection. Every conversion listed in 2 yields a fresh +1 that the coercion site registers (`lower_coerce_arg`, `coerce_if_branch`, `register_nr_projection`, the boxed match scrutinee).
4. **Match.** A raw `S | Null` scrutinee is not boxed when every arm is a catch-all, `is Null` (a pointer-null test) or `is Variant` with a sound tag discriminator: the discriminator is a `SumTagEq` that codegen null-guards. Any other arm shape boxes the scrutinee once (a fresh +1 box, released with the match). A `S | Null` `if` / `match` result owns one reference per arm (or null). Field reads in a narrowed arm go straight to the node (`lower_sum_scrutinee_raw` re-types the slot to `S`). `==` against `null` is a pointer test; any other `==` boxes both sides, compares with `lin_tagged_eq` and releases the boxes.
5. **Boundaries that stay boxed.** Arrays (`(S | Null)[]`), map values and object fields hold boxed values, as `S[]` already does: an array element / `push` / `set` value is boxed (a fresh materialized map or the null box); an object-literal field keeps the node packed in a `TAG_SUMNODE` box (null stores the null box); reads project back into a fresh +1 node, which the `Index` lowering and the combinator element reclaim (`free_combinator_sealed_elem`) release. Intrinsic and dynamic-type-test operands (`toString`, interpolation, `IsType`, `HasPattern`, `MatchesSchema`) are boxed at `FuncBuilder::emit`. A closure called through the boxed closure ABI projects an `S | Null` argument in its wrapper and releases it after the call (also fixed for plain sum arguments in the partial-application wrapper); an INDIRECT call whose declared result is `S | Null` gets the NullableRecord closure-return bridge (call at the boxed ABI type, then a projecting `Coerce`).
6. **Related fixes on the same paths.** A sum-typed `var` at module scope or in a captured cell no longer takes the raw sum-scrutinee path (`lower_sum_scrutinee_raw` read a stale `slots` temp: an LLVM dominance error); a `*SumNode` element of an array literal frees its box shell; the partial-application closure wrapper releases a sum argument it projected; and a call argument whose physical temp is still the boxed union it was narrowed from (`match back … else => evN(back)` over a `fromJson` result) is projected for an `S | Null` parameter as it already was for an `S` one (#159 fixed the matching `LocalGet` narrowing).

7. **Review follow-ups (#162).**
   - *Layout identity.* "Same pointer" requires the same NODE LAYOUT, not just the same discriminant list: `Type::same_sum_tags` also compares every variant's payload fields (names, order and slot types; a recursive child is a node pointer in any expansion). `{k:"a", x:Int64, v:Int32} | B` into `{k:"a", v:Int32} | B | Null` is re-projected (it was read at the wrong offsets).
   - *Captures.* An `S | Null` — and a plain `S`, which wrongly used `Tagged` — is captured as `CaptureRelease::SumNode` / `CAP_SUMNODE`: retained on capture, released by `lin_closure_release` via the null-safe `lin_sumnode_release_self`, and deep-copied to an `async` worker by `clone_sumnode` (no shared non-atomic refcount). `clone_sumnode` copied from the payload (offset 24) and so dropped the inline tag at offset 16: every cross-thread clone read back as variant 0; it now copies from the tag.
   - *Merge ownership.* The `null` branch of an `S | Null` merge counts as owned (its release is a no-op), so `if c then e else null` stays registered. An `S | Null` value merging into a wider boxed union is boxed into an independent copy: the merge owns the box and the raw node is released by its own scope. `lower_match` uses `coerce_if_branch` for every arm when the result is `S | Null`, or a boxed union reached from a `*SumNode` / `S | Null` arm, and then owns the merge.
   - *Recursive sub-unions (#163).* The resolver records each sum alias's discriminant list (`Type::register_sum_alias`, cleared per compilation); `Type::sum_self_alias_consistent` holds when a recursive sum's `Named(n)` self-references really name a union with its discriminants. `nullable_sum` rejects an inconsistent sum (a narrowed `Neg | Add | Null` of `Ex` stays on the boxed path), and an `S | Null` is never projected into an inconsistent sub-union (the pre-ADR-099 pointer pass-through is kept), so the projector no longer recurses until the stack overflows. Superseded by item 8.

8. **Amendment (#163): recursive sub-unions.** A sub-union of a recursive sum reaches the pipeline in two forms. The DECLARED alias (`type Op = Neg | Add` with `Ex = Num | Neg | Add`) is expanded by the resolver with `Ex` outside the cycle, so its children are full `Ex` unions: it already passes the gate as a NON-recursive sum whose child slots hold `Ex` nodes (the "layout whose children point at `Ex`" option comes for free). The NARROWED form (an `Ex` scrutinee's `else` arm after `is Num`) keeps `Named("Ex")` children, which every SumNode helper reads as the sub-union itself. Options considered: (a) give the narrowed form that same child-points-at-`Ex` layout, which means teaching the descriptor / construct / projector / materializer / child-read helpers that a `Named(n)` child may name a different sum, or unrolling the type in every checker path that subsets a union; (b) keep it boxed and make the boundaries convert. Chosen: (b), the smaller change, with the two hot paths kept cheap.
   - *Gate.* `sum_type_discriminant` admits a recursive sum only when its self-name `n` is a registered sum alias with this union's discriminant list and node layout (`sum_alias_matches`; the same check ADR-100 applied to nullable children now covers every recursive child). The narrowed `Named`-children form, and a reordered union of the same variants, are boxed unions. Recursive sums only come from non-generic aliases, which the checker registers before checking values (`register_module_sum_aliases`; `register_sum_alias` registers the candidate before asking the gate), so no real sum loses its SumNode layout. `sum_self_alias_consistent` and its two pass-through special cases are removed: nothing inconsistent reaches the sum paths any more.
   - *Narrowed reads.* A `*SumNode` slot (local, cell or global) read at a narrower UNION whose representation differs (`sum_read_narrowed`: the boxed recursive sub-union, or a non-recursive sub-union with its own positional tags, e.g. `B | C` of `A | B | C`) is a `Coerce` into that type, a fresh +1 registered owned. Before, the raw node flowed on under the sub-union's static type, and consumers that do not re-project (a match / `if` merge, `push`, a map store) mis-read it: `else => e` into a `BC | Null` result read `B` as `C`, and into `Op | Null` read the node as a box. `type_repr_differs` also reports two sums with different node layouts as a change.
   - *Fast paths.* Converting at every narrowed read would make `else => size(e)` (a call back into the full sum) and a nested `match e` in an `else` arm O(subtree) per level. A call argument whose param takes the stored sum's node as is (same layout, its `Named` alias, `S | Null`), and a match scrutinee, read the local at its STORED sum type instead (`widen_narrowed_sum_local`): the same node, no conversion. A `Named(n)` param qualifies only when `n` is registered with the stored sum's layout. Costs per use are tabulated in PERFORMANCE.md §5.21.
   - *Generic recursive aliases* (`type Tree<T> = Leaf<T> | Node<T>` with `Node<T>` referring to `Tree<T>`) are rejected by the resolver ("requires 1 type argument(s)"), so no generic recursive sum reaches the gate; `test_generic_recursive_sum_alias_is_rejected` pins this.
   - *Boundaries.* Codegen's `*SumNode` → different-layout sum `Coerce` materializes and re-projects (it boxed the node, so an `Op` param got a `TaggedVal*`). A call to a top-level function converts each argument against the callee's DECLARED parameter type (`LowerCtx::global_fn_params`) when the call's signature still names a `Named` alias for a sum parameter (a forward or recursive reference), so a boxed sub-union is projected into the callee's own sum. Any other boxed sub-union of `n` reaching a `Named(n)` parameter is a compile error (`push_lowering_error`), never a box passed where a node is read. A narrowed local captured by a closure is captured at its stored sum type (`capture_value_ty`). The exhaustiveness check ignores a `Null` member when it looks for the discriminant, so `match o: Op | Null` with `is Null` plus variant arms type-checks (it needed an `else`).
   - *Cost.* Values flowing between the narrowed form and a declared `Op` / `Op | Null` slot are converted (materialize, then project): O(subtree) per crossing, as any boxed-to-sum boundary.

**Consequences.** `benchmarks/sum_nullable_param.lin` (a depth-20 tree, five `Expr | Null` walks) runs at the same speed and memory as the same walk through an `Expr` parameter. Nullable sum CHILDREN (`E | Null` inside a variant, ADR-095 rule 4) are unchanged and still box the whole sum: that is stage 2, which now only needs the child slot (a read becomes a borrowed `NullableSumNode` load). Recursive sub-unions (#163) are handled by item 8. Not done here: keep-packed array elements (an `(S | Null)[]` read still projects the element's subtree, as `S[]` reads do), and the pre-existing per-kept-element leak of the generic boxed `filter` (also on master for any boxed object element).

## ADR-100: Nullable sum children (`E | Null` inside a variant) are inline nullable `*SumNode` slots

**Status**: Accepted (stage 2 of issue #87). Implements step 2 of ADR-098's revised staging on top of ADR-099. Lifts ADR-095 rule 4 for nullable SUM children; nullable RECORD fields inside a variant (`P | Null`) are unchanged (stage 3, done in ADR-101).

**Context.** `type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }`, `type Expr = Num | Add` was rejected by `sum_type_discriminant` (ADR-095 rule 4) and ran on the boxed union: `benchmarks/sum_nullable_child.lin` (depth 22) took ~10x the time and ~8x the memory of the same tree with non-nullable children. ADR-098 left one open question: inside a variant, `Named(X) | Null` may name the sum itself (`Expr | Null` in `Add`) or a variant record's own alias (`type B = { "k": "b", "c": B | Null }`, `type E = A | B`); the two expand to the same structure.

**Decision.**
1. **Telling the two apart: the sum-alias registry.** `sum_type_discriminant` admits a variant field `Named(n) | Null` (`n` the sum's unique recursive self-name) only when `n` is a registered sum alias whose discriminant list equals this union's (`Type::sum_alias_has_tags`). A variant record's own alias (`B`) is never registered as a sum, so that shape stays boxed. `register_sum_alias` registers the CANDIDATE discriminant list first (the gate needs it to decide eligibility) and withdraws it when the sum turns out ineligible. The registry now maps a name to every list registered under it (two modules may each define `Expr`), so it only grows within a compilation.
2. **The registry is deterministic and not keyed by bare name.** Each entry keeps the expanded union next to its discriminant list, and a lookup also compares node layout (`same_sum_layout`: variants, ordered field names, slot types; a recursive child matches in any expansion), so two modules that each define an `Expr` cannot admit each other's unions. The checker registers every non-generic top-level type alias right after the module's type decls are resolved (`register_module_sum_aliases`), not only when an annotation happens to name it. `TypedModule.sum_aliases` records exactly the aliases THIS module's decls registered (never other modules' entries, so a warm build sees no alias a cold one would not), and a cache hit re-registers them (`Type::restore_sum_aliases`), so a cached import decides exactly as a fresh check did (this also covers the recursive-sum gate, ADR-099 item 8). `CACHE_FORMAT_VERSION` is 13.
3. **The slot.** A nullable child is an 8-byte `KIND_SUMNODE` descriptor entry holding a raw `*SumNode` or null; the runtime drop / freeze / `clone_sumnode` walks were already null-safe. Codegen's `is_sum_recursive_child` accepts the nullable form, so the descriptor, construct (`sumnode_construct` stores the pointer) and child read (`sumnode_recursive_child_get`) are shared with non-null children; `sumnode_slot_size` also sizes a narrowed variant's unrolled `S | Null` field as 8 bytes. Construction (`try_lower_sum_literal`) coerces the field value to the flattened `S | Null` (`nullable_sum_slot_ty`): identity for `S`/`S | Null`/`null`, a projection from a boxed source; a nested literal is built straight into the child sum (no projection, no second owned registration).
4. **Null arms.** The materializer (`lin_summat_*`) boxes a null child as the null box; the projector (`lin_sumproj_*`) maps a missing key / `TAG_NULL` to null (`project_nullable_sumnode`).
5. **Reads.** `node["l"]` in a narrowed arm is a BORROWED `NullableSumNode` load (`sum_recursive_child_field_ty` returns the `S | Null` field type; the FieldGet carries the sum as `obj_ty`). It counts as borrowed for the tail-call retain (`note_borrowed`), so `walk(e["l"], acc + 1)` gives the slot its own reference. An un-narrowed read (`z["c"]`, typed `S | Null`) projects the materialized value (`finish_owned_box_result`).
6. **Drop in constant stack.** `lin_sumnode_release` pushes every non-null recursive child on an explicit work stack (`DropStack`: one inline slot, a heap overflow only for nodes with two or more children) and loops, so a deep tree drops in constant native stack whichever side it leans. `lin_sealed_release` / `lin_sealed_drop_at_zero` do the same for nested `KIND_SEALED` children, so a 200000-deep `T | Null` record chain no longer overflows either (it did on master for both shapes).
7. **SumNode RC fixes found by the new tests** (each also affected non-nullable sums): redundant-read elimination no longer shares a fresh sum projection (`m["h"]` read twice released one node twice); `(S | Null)[k]` results are registered owned instead of CloneBoxed/retained again; `==` with a plain SumNode operand releases its materialized box; a fresh `*SumNode` element of an array literal keeps its own registration (the box is a materialized copy); a `match` whose result is a sum owns one reference per arm when every arm is a same-layout sum value or an object literal (`swap`-style arms leaked every rebuilt node; an arm of a wider union keeps the projecting path); the array-element read of a sum releases the `lin_array_get_tagged` box; combinator elements of sum type are released as nodes (`FreeBoxShell` on a node freed it without its children), and a fresh sum `map` result is released after its materialized push (only when the callback result is a fresh allocation not owned by a scope — `x => t` returning a captured sum gives up nothing). Review follow-ups (#198): a nullable child slot filled through a projection (`mk(1): Num` into `Ex | Null`) moves the fresh projection into the node instead of leaving it registered for the scope to free; `==` against a sealed variant record releases the materialized map box, not just its shell; a captured `var` / global of a plain sum is released as a node on reassignment and cell teardown (it went to `lin_tagged_release`, crashing `var acc: Ex` reassigned in a closure).

**Consequences.** `benchmarks/sum_nullable_child.lin` runs at the speed and memory of the non-nullable tree (PERFORMANCE.md §5.20). `type E = A | B` with `B`'s own `B | Null` child, and `P | Null` record fields inside a variant, still use the boxed union (stage 3, done in ADR-101). Known gaps, pre-existing for every SumNode sum: an un-narrowed child read materializes the receiver's subtree; the generic (non-inlined) `filter` leaks per kept element; a boxed literal argument to `fromJson` leaks its box shell.

## ADR-101: Nullable record fields in sum variants, a variant's own nullable alias, and un-narrowed sum field reads

**Status**: Accepted (stage 3 of issue #87). Completes ADR-098's staging on top of ADR-099 / ADR-100. Lifts ADR-095 rule 4 entirely.

**Context.** After ADR-100 three shapes still left a sum on the boxed path, or paid O(subtree) per read:
1. a variant field typed `P | Null` with `P` a sealed record (`{ "k": "add", "meta": Meta | Null, … }`), still rejected by ADR-095 rule 4;
2. a variant record that refers to its own alias (`type B = { "k": "b", "c": B | Null }` inside `type E = A | B`): the field is `Named("B") | Null`, which ADR-098 called ambiguous with a nullable sum child, and ADR-100 kept boxed;
3. `z["c"]` / `z["id"]` read on a sum or `S | Null` value without matching first (a param, a call result, a map read, a narrowed top-level `val` read from a closure): codegen's `Index` materialized the receiver's whole subtree into a map to look one key up.

**Decision.**
1. **`P | Null` record fields are nullable sealed-record slots.** `sum_type_discriminant` no longer rejects a nullable record field. The slot is an 8-byte `KIND_SEALED` descriptor entry holding a raw `*sealed P` or null, the same value a `P | Null` has everywhere else (ADR-067/095); the runtime drop / freeze / `clone_sumnode` walks were already null-safe for `KIND_SEALED`. Construction (`try_lower_sum_literal`) coerces the field value to the slot type (a nested literal is built sealed directly; a boxed source is projected and the projection registered for the scope), and `sumnode_construct` stores the raw pointer and retains it (it used to box it, reading the slot type as a union). The materializer boxes a non-null slot as `TAG_RECORD` (null → the null box); the projector (`lin_sumproj_*`) projects the slot through `project_named_nullable_field` (`TAG_NULL` / a missing key → null) and releases its fresh projection after the construct retained it. A narrowed read (`e["meta"]` in an `is Add` arm) is a borrowed pointer load, like a sealed record's nullable field; `sumnode_field_get` returns the pointer unchanged between the two nullable-record spellings (`Named(B) | Null` slot, unrolled `{..B..} | Null` result).
2. **A variant's own `B | Null` is a nullable RECORD slot, not a sum child.** Option chosen from ADR-098's analysis: the field's type names the record alias, and a `B | Null` value is a raw `*sealed B` everywhere else, so storing that pointer means a child read is a borrowed load and a walk through `b["c"]` crosses no representation boundary. Resolving it through the sum instead would store a `*SumNode`, and every read back into `B | Null` would convert. To tell the two `Named(n) | Null` cases apart, the sum-alias registry gains a RECORD side: every non-generic top-level alias whose body is a sealed record is registered (`Type::register_record_alias`, before the module's sum aliases so a sum whose variant needs it is eligible on first registration), persisted with the module's sum aliases in `TypedModule.sum_aliases` and restored on a cache hit (`CACHE_FORMAT_VERSION` 14). In the gate, a `Named(n) | Null` field is a nullable sum child when `n` is a registered sum alias with this union's tags and layout (ADR-100); a nullable record slot when `n` is a registered record alias; otherwise (a sub-union alias on the expansion path, a mutually recursive sum) the sum stays boxed. `sum_recursive_self_name` ignores a record alias's `Named(n) | Null`, so a variant may carry both a sum child and its own record child. In practice such an `n` can only be the variant itself (an alias on the expansion path of the variant's own fields), so codegen resolves its fields through `named_records`, as it does for a plain recursive record.
3. **Un-narrowed field reads go straight to the node** (`try_lower_sum_field_read`). For `x["f"]` whose receiver is physically a `*SumNode` / `S | Null` (an un-narrowed sum, a sub-union-narrowed local read at its stored sum, or a narrowed top-level `val` read from a closure via `GlobalValGet`) and that the borrowed narrowed-slot fast path does not serve: a null `S | Null` receiver reads `Null`; a receiver whose static type proves the variant reads the field at its constant offset with no tag test; otherwise a `SumTagEq` chain over the variants that carry `f` reads each one at its own offset, a variant without `f` reads `Null` (safe access), and when every variant carries it the last needs no test. When every arm is the same packed pointer as the result (a child, a nullable record) or null, the merge stays BORROWED exactly like the narrowed fast path; otherwise every arm owns a +1 (a retained pointer, a fresh box of a scalar, a retained heap field) and the merge is registered. This also fixes a `PHI node operands are not the same type` codegen error for a narrowed top-level `val` read in a closure (`match t is Add => t["id"]` inside `() => …`), where the old path handed a box to an `Int32` merge.
4. **Related fixes on the same paths** (each pre-existing for sealed records or every SumNode sum):
   - A function that returns a borrowed packed-pointer read as is (`(w: W): Meta | Null => w["meta"]`) now retains it: the caller releases a call result, so the parent's child was over-released (a use-after-free in a loop).
   - A resolved `P | Null` coerced into a boxed union / Json argument or slot (`print(e["meta"])`) registers the fresh `box_nullable_record` box; it leaked one box and a struct reference per evaluation (`register_nr_projection`, `is_fresh_nr_box`).
   - Interpolating a sum value (`"${e}"`) materializes it first; the tagged formatter read the node's refcount word as a tag and printed `true`.
   - A sum spread into an object literal (`{ ...e }`) is materialized first; the spread walked the node as a map and crashed.

5. **Review follow-ups (#223).**
   - *The record registry is layout-keyed, and the record must be the variant itself.* `RECORD_ALIASES` maps a name to every record body registered under it, and the gate admits `Named(n) | Null` as a record slot only when a record registered as `n` has exactly the enclosing variant's ordered fields (`record_alias_is_variant`). A bare-name check let a stdlib record (`std/datetime`'s `Duration`) turn a user sum `type Duration = Num | Add`'s `Duration | Null` SUM children into record slots (a crash). It also makes a variant self-alias that carries a sum child (`B = { "c": B | Null, "e": E | Null }`, whose standalone body expands `E` differently) stay boxed, instead of reaching the broken standalone layout.
   - *No name lookup in codegen.* Because the gate proves the slot's record is the enclosing variant, the projector resolves it from the variant's own fields (`sum_nullable_record_slot`), and construction coerces the value to the resolved `{..variant..} | Null`. `named_records` (harvested by name, possibly missing for an imported or re-aliased record) is never consulted, and `sumnode_construct` refuses (compiler panic) a value that reaches a nullable record slot unconverted rather than storing a box there.
   - *A registered fresh box is not also shell-freed.* `register_nr_projection` reports whether it registered the box; `coerce_and_own_store` and the captured-cell / global assignment paths skip their `FreeBoxShell` for it (a `P | Null` assigned into an `AnyVal` `var` freed the shell twice).
   - *Un-narrowed reads respect the receiver's static variants.* A sub-union-narrowed local read at its stored sum only tests the sub-union's variants, and a result type that cannot hold `Null` gets no `Null` arm.

**Not done / found.** Pre-existing on master, unchanged here: a sealed record whose field refers back to a sum (`type Meta = { "parent": Expr | Null }` inside `Expr`'s variant) reads that field as a nullable sealed record (wrong values, with or without this change); a variant self-alias that also carries a sum child (`B = { "k": "b", "c": B | Null, "e": E | Null }`) breaks the standalone `B` record's own `e` field (master segfaults; this change keeps that sum boxed but does not fix the record); `keys(e)` on a sum leaks the materialized map; `frozen(e)` on a sum double-releases the node; a record literal whose field is an `if … then { … } else null` expression crashes inside `mk` (`{ "w": n, "meta": if … }`). An `if c then { … } else null` returned as `P | Null` still builds a boxed map and projects it (the literal is not directed at `P`), so `meta(d)`-style helpers pay one projection per call.

**Consequences.** Every shape issue #87 listed is now unboxed; ADR-095 rule 4 is gone. A nullable record field costs what it costs in a sealed record (an 8-byte pointer slot, a borrowed read). Benchmarks in PERFORMANCE.md §5.23.

## ADR-103: Promises are atomically refcounted values; `await` returns a copy (#170)

**Problem.** `async()` leaked a 32-byte `LinPromise` plus its `Arc` (and, for a never-awaited promise, the
resolved result) every call, because `TAG_PROMISE` RC was a no-op. Freeing the promise on `await` was not an
option: the documented model lets the same promise be awaited twice.

**Decision.** A promise is an ordinary refcounted value.
- `LinPromise` carries an **atomic** `rc` (it can be captured by an `async` thunk and awaited on another
  thread). `TAG_PROMISE` now participates in `lin_tagged_retain`/`release`, the array element release/overwrite
  paths, and `release_tagged_payload_pub` (maps, objects, closure envs), so locals, captures, containers,
  `AnyVal` boxing and returns follow the existing owning-model RC with no IR change.
- The promise's shared state (`Arc<(Mutex<PromiseState>, Condvar)>`) is also held by the worker thread, so the
  worker keeps its own reference until it publishes. `PromiseState::drop` frees the resolved value, so the
  result lives exactly as long as the last of {any promise reference, the running worker}. A promise released
  before it is awaited detaches its worker (or joins it if it has already finished); the worker frees the result.
- `await` returns an **independent deep copy** of the result (`lin_transfer_clone`), taken under the state lock,
  so awaiting twice (or from two threads) is sound and returns the same value. `parallel`/`retry` own the
  promises they spawn themselves and MOVE the result out instead (no copy), then release the promise.
- Crossing a thread boundary (a captured `Promise` in a deep-copied thunk env) SHARES the promise with an atomic
  +1 rather than copying it, like `Shared<T>`. ADR-022 rules (no `var` capture, non-transferable returns) are
  unchanged.
- A fresh opaque-handle element (`Promise`/`Shared`/`Stream`/`Opaque`) moved into an array literal now frees the
  orphaned source box shell (it leaked one 16-byte box per element).

**Cost.** The first `await` of a large result now copies it rather than moving it. A move-on-last-reference
fast path is possible later (it needs the awaiting reference to be provably the last).

**Follow-up (#232).** Array element release/overwrite now also releases `TAG_SHARED`/`TAG_STREAM` elements
(they leaked each element's box). A union result of an INDIRECT (closure) call is now registered as owned
like direct calls: closure bodies already clone a borrowed union result at the return boundary (da9ec08), so
the result is always a fresh +1 box; previously `match f() is Error` on a closure call leaked it.

## ADR-102: Mutable containers are invariant in their numeric element type (#110)

**Context.** `is_compatible_env` treated `Array<T>` and `Map<K, V>` as covariant in the element/value type, including numeric widening. A `{ String: UInt8 }` could be passed where `{ String: Int32 }` was expected and, if the callee wrote `1000`, the narrow container ended up holding an out-of-range value (and, for flat scalar arrays, a mismatched representation).

**Decision.** `Array<A> -> Array<B>` and `Map<K, A> -> Map<K, B>` (including the `{ String: AnyVal }` any-map sink arm) are rejected when `A` and `B` are distinct numeric types, at any nesting depth (the check recurses through the same arm). Widening requires an explicit copy (`.map(...)`, `fromEntries`) or a changed declaration. The error says so: "`{ String: UInt8 }` is not assignable to `{ String: Int32 }` because maps are mutable ...; copy with `.map(...)`/`fromEntries` or change the declared type".

**Scope.**
- Fresh, non-empty array/map literals passed as call arguments are exempt at their top level (`fresh_arg_compatible`); literals checked against an annotation or pushed into `if`/`match` branches adopt the expected type, so `val xs: Int32[] = [1, 2]` and `val m: { String: Int64 } = { "a": 1 }` are unchanged.
- `AnyVal` / union boundaries are unchanged: `Int32[] -> AnyVal` stays allowed (the runtime's flat-array write faults from #152/#155 guard it), as is object width subtyping and non-numeric covariance.
- `FixedArray` (tuple literal types) and read-only `Iterator<T>`/`Stream<T>` stay covariant.
- Generic calls such as `push(bytes: UInt8[], x: Int32)` previously inferred `T = Int32` through the covariant array, silently truncating `x`. They now fail and the caller narrows explicitly (`toUInt8(x)`).
- Record fields were the residual hazard here; closed by ADR-104.

**Fallout.** `stdlib/encoding.lin` (base64/hex/percent decoders pushed Int32 values into `UInt8[]`) and `examples/raspberry-controller/tlv.lin` now narrow with `toUInt8`.

## ADR-104: Record fields are invariant in their numeric type (#230)

**Context.** ADR-102 left record fields covariant: `{ "x": UInt8 }` flowed into `{ "x": Int32 }`, and `w["x"] = 1000` through the wider alias left the narrow record holding an out-of-range value.

**Decision.** In `is_compatible_env`'s Object/Object arm, a field whose value type is numerically widened to a distinct numeric target type is rejected (`field_numeric_widened`), looking through unions (`UInt8 | Null -> Int32 | Null`). Nested records, record fields of arrays/maps and union members are covered because the check recurses through the same arms. Width subtyping on extra fields, non-numeric covariance and checking fresh literals against an expected type are unchanged. The error explains that record fields are mutable and suggests an explicit conversion or a changed declaration.

**Fallout.** Only `stdlib/datetime.test.lin`: two untyped literals were widened to `Date` implicitly (`Int32` -> `Int64` fields); they are now annotated `: Date`.

## ADR-105: Delete columnar (0xFC) and compile-time inline (0xFE) record arrays (simplification stage 0)

**Context.** The simplification programme (stage 0, maintainer decision to delete both layouts). Neither layout fired on any of the 40 benchmark programs (`PERFORMANCE.md` §5.7 already called them "neutral, fire on nothing"). The compile-time `inline` flag also gave arrays value-copy semantics that contradict the reference semantics in the spec, and every array consumer carried an arm for each layout.

**Decision.** Removed: the 0xFC columnar array (runtime `columnar.rs`, `Layout::ColumnarArray`, `MakeArray.columnar`, the `lin_columnar_*` codegen paths, the `examples/columnar-poc` example) and the compile-time 0xFE decision (`MakeArray.inline`, `Layout::PackedSealedArray.inline`, `escape::analyze_array_inline`, the statically-inline arms of `compile_ir_sealed_array_field_get` and sealed `push`). Compiled code now always builds sealed-record arrays as 0xFD pointer-backed arrays.

**Kept.** The runtime 0xFE storage format. It is still produced by `frozen()` (the freeze-repack RAPTOR's memory depends on), by thread transfer, and by detached projection copies (`alloc_like`, `sealed_array_project_owned`), and every compiled read already dispatches on the runtime `elem_tag`. Columnar may return later as an explicit opt-in (`@columnar`) on top of the simpler base.

**Follow-up.** The runtime's `alloc_like` (behind `append`/`prepend`/`unique`) used to build a fresh *mutable* 0xFE array from a frozen 0xFE source, but sealed `push` and index-set always use the 0xFD pointer-slot write paths, so pushing into or assigning to the result corrupted the heap. It now yields a 0xFD array for any sealed-record source, so 0xFE exists only frozen/immutable (or as a detached read-only copy).

## ADR-106: One type classification (`lin_check::classify`) replaces the hand-written class predicates (simplification stage 1)

**Context.** "What kind of runtime value is this type?" was answered by a dozen predicates in `lin-ir` and `lin-codegen` (`is_union_ty`, `Codegen::is_union_type`, `is_union_owning_ty`, `is_union_clonebox_ty`, three `is_concrete_rc_ty` variants, `needs_owning`, `is_packed_child_ty`, ...), each a `matches!` over `Type` plus some of the nullable-record / nullable-sum exclusions. They differed in which exclusions they applied, and the differences were documented only in comments ("DIVERGENCE from ...", "mirrors ...").

**Decision.** `lin_check::classify::classify(&Type) -> TypeClass` computes the class once (`Scalar`, `Heap(kind)`, `NullableRecord`, `NullableSum`, `Sum`, `NamedNullable`, `Boxed(kind)`), built on the existing gates (`sealed_fields`, `sum_type_eligible`, `nullable_sealed_record`, `nullable_sum`). Every predicate above is now a one-line query on it. Behaviour is unchanged on purpose: the historical differences (the lowerer treats a nullable record as not-a-union while codegen does not; `lower::is_rc_type` excludes nullable records while `ir::is_concrete_rc_ty` includes them) survive as separately named queries (`is_boxed_union` vs `is_boxed_union_codegen`, `is_plain_rc` vs `is_concrete_rc` vs `is_concrete_rc_codegen`), so they are visible and greppable instead of silent. A frozen copy of the old bodies (`lin_ir::classify_drift`) is compared with the live predicates over every lowered type of the stdlib/example/benchmark corpus (`LIN_CLASSIFY_DRIFT=1`, CI); the full LLVM IR of all benchmarks is identical before and after (`scripts/ir_compare.py`).

**Not done here.** `classify` describes what the *type* determines today. The physical form of a temp can still differ (a packed struct whose static type was widened, a flat `Scalar | Null`); stage 4 stores a declared repr per temp, and the remaining inline `matches!(ty, Type::Union(_) | Type::TypeVar(_))` style checks (`box_unbox_elide`, `redundant_read`, `boxing.rs`, `sink_pure_val`) ask different questions and move to the conversion table in stage 5.


## ADR-107: Module-qualified declaration identity (`Name@<tag>`) (simplification stage 3)

**Context.** A `type` declaration's identity was its bare name. `Type::Named(n)` (the cycle-breaking reference of a recursive type) and the sum/record/union registries were all keyed by that string, so two modules that each declared a `Node` or `Expr` collided: ADR-100 and ADR-101 papered over it with layout comparison (`sum_alias_matches`, `record_alias_is_variant`), #209/#211 with a conservative "ambiguous names" rule in exhaustiveness, and #268 (an aliased import `Node as LNode` next to a local `type Node`) remained open: a false non-exhaustive error and a wrong runtime `is LNode`.

**Decision.** Every `type` declaration gets a module-qualified id `Name@<tag>` where `<tag>` is a short hash of the declaring module's RESOLVED IDENTITY: its path relative to the project root (the entry module's directory; `std/...` for the embedded stdlib), `Type::module_tag_for` / `Type::rel_module_path`. Not its source text: two modules with identical text at different paths get different tags, a comment edit does not move any declaration id (so it does not invalidate dependents' cache entries, which fold in only the module's signature hash), and the tag is the same on every machine and checkout location. The tag is also part of the module's own cache key, so a cached typed module is reused only under the tag it was checked with. The id is the payload of every `Type::Named` cycle reference and the `name` of every `Object`/`Map` that came from a declaration (display strips the `@tag`, `Type::decl_display_name`). The type env holds a declaration under both its local name (possibly an import alias) and its id; `canonical_type_key` maps either to the id, and `resolve_named_cycle` uses it for cycle detection, so a `Named` reference resolves to the declaration that created it regardless of what the importing module calls things or declares itself. A `Named(id)` can reach a module that never imported the declaring one (re-exports, imported function signatures), so each module persists its own declarations (`TypedModule.decls`, `module_tag`) and the importing checker is seeded with the declarations of every module resolved so far (`Checker::seed_foreign_decls`); there is no process-wide table (an earlier draft leaked one per declaration, which a long-lived LSP cannot afford). The LSP computes tags and seeds declarations the same way as lin-compile, so editor diagnostics follow the same identity model as `lin check`. `ModuleSignature` carries the tag so importers rebuild an imported type's id. The sum/record/union registries are now keyed by id, so they cannot collide by construction.

**Removed.** The #211 `ambiguous_type_names` machinery and its diagnostic text; the #268 `import_type_origins` special case in `is Alias` patterns; the bare-name `n == m` in exhaustiveness' `Named`/record overlap (ids are compared). Exhaustiveness is now exact for same-named types from different modules: `is LNode` + `is Node` covers `LNode | Node`, either alone does not.

**Kept on purpose.** The layout-comparison helpers (`same_sum_layout`, `sum_alias_matches`, `record_alias_is_variant`) and the three registries still exist: they now answer "is this id a sum/record/union and what are its tags", with the layout comparison as a harmless redundancy; they are removed with the sum-as-record work (D3), when a sum's identity IS its declaration. A tag-less checker (unit tests, the LSP) keeps bare-name ids, i.e. the old behaviour.

**Effect on generated code.** None beyond symbol names: the full LLVM IR of all 40 benchmarks, with and without optimisation, is identical to before after stripping module tags and the content hashes embedded in descriptor/projector names (`scripts/ir_compare.py`; `--strict-names` shows the raw text difference). `CACHE_FORMAT_VERSION` 15.

**Known limitation (#296).** Fixed by ADR-108.

## ADR-108: Imports are keyed by canonical module identity, not by the importer's spelling (#296)

**Context.** The resolver, the checker's import tables, the module cache and codegen symbol mangling were all keyed by the path string as spelled in the importing file. Two different modules reached by the same spelling from different directories (`./leaf` from `a/mid.lin` and from `b/mid.lin`) were conflated: the first registered won, silently, for both values and types. The same file reached by two spellings was compiled twice.

**Decision.** The import graph is keyed by the canonical file path (as before), and while it is built every `Stmt::Import::path` is rewritten to the module's canonical *key*: `std/...` unchanged, a user module as its path relative to the project root (the entry module's directory) with `.lin` removed and `./` prefixed (`./a/leaf`, `../shared/x`). The rewritten path is what the checker, `ModuleSignature`/`import_*` tables, the `cache`/`import_order`, `replace` bookkeeping and codegen mangling see, so they all key on identity with no further change, and each module is compiled exactly once however many spellings reach it. The key is deterministic across checkouts, like the module tag (ADR-107). The LSP does the same on a copy of the analysed AST (`module_key` in `lin-lsp`), keeping the user's spellings in the AST used for navigation and completion.

**Consequence.** Diagnostics that print an import path print the canonical key (`./a/leaf`), not the spelling.

**Follow-ups folded in (PR review).** (1) Symbol prefixes: `lin_common::mangle_module_key` keeps the readable form for `std/...` (other passes match `std_iter_*` by name) and, for user keys, appends a 64-bit FNV-1a hash of the exact key, since sanitising `/`, `-`, `.` alone is lossy (`./a_b/leaf`, `./a/b_leaf`, `./a-b/leaf`). The checker's `replace` symbols use the same function. (2) A module's own imports resolve from the canonical (symlink-resolved) path's parent, in the compiler and the LSP. (3) A bare entry filename (`lin build main.lin`) uses `.` as the project root, so keys and hence symbol names do not depend on the checkout path. **Not done:** a dependency that imports the entry module back is a supported import cycle (`test_circular_import_function_reference_compiles_not_stack_overflow`), and the entry is still compiled a second time as an ordinary module of that cycle (its init code runs in both copies). Fixed by ADR-120 (#298).

## ADR-109: Producer-declared reprs are checked against the resolved table; closure tail calls map to user params (simplification stage 4)

**Context.** `repr::analyze` seeds each temp from its producer (instruction result or parameter type), then joins seeds over carry classes (`Phi`/`Copy`/`Bind`/no-op `Coerce`/self-`TailCall` arg to param). Nothing checked that the join only *fills in* inherited temps; a join that changed what a producer declared was invisible, because the later oracle/verifier compare against the already-joined table.

**Decision.** `analyze_detailed` exposes the declared (pre-join) repr of every temp and its carry-class root. `declared_violations` is the checker: every temp with a non-`Unknown` declared repr must resolve to it. It runs in `repr::run` under `debug_assert` (so every debug-binary run, i.e. the whole CI test matrix incl. stdlib/examples/RAPTOR, enforces it). One documented exemption: a class mixing unboxed scalars of different widths (a phi over `UInt32` and `Int32` values that the lowerer leaves to codegen's numeric widening) is demoted to `Boxed(Opaque)`, which no scalar consumer reads. `LIN_REPR_DRIFT=1` additionally prints, per temp, where the resolved repr differs from the producer's declaration or from `type_seed(static type)` (the flow-sensitive cases of the simplification plan, section 2.2: tail-call param joins, `Const Null` into nullable records/sums, a `Phi` of a record into a nullable record). Over stdlib, examples, tests and RAPTOR the declared reprs are overridden only by the exempted mixed-width phis; the type-vs-resolved list is the work list for the conversion table (stage 5).

**Bug found and fixed.** The checker flagged RAPTOR closures: a self-`TailCall`'s `args` do not include a closure's implicit env pointer (`params[0]`), but `repr`, `escape`, `ownership_verify` (via `carry::classify_tailcall_carry`) and `bounds_elide`'s TCO induction matched `args[i]` with `params[i]`. For closures that joined each loop argument with the wrong parameter (and the env pointer with a scalar). New `LinFunction::user_params()` is the one place that applies codegen's `env_offset`. No emitted code changes on the benchmark corpus or RAPTOR (LLVM IR identical), but `escape` and `bounds_elide` were reasoning about the wrong parameters, so their decisions for a closure with a stack-allocatable or induction-nonnegative argument were unsound in principle.

**Not done (deliberately).** Declaring a repr at `alloc_temp` time in the lowerer: later IR passes (`box_unbox_elide`, `rc_elide`, ...) rewrite instructions and allocate temps after lowering, so a declaration made at lowering would go stale. The producer declaration stays computed from the instruction itself (`seed_instr`), now with a checker; the "one repr per temp, explicit `Reinterpret` on widening" rule needs the conversion table and moves to stage 5.

## ADR-110: A named conversion table in the lowerer (simplification stage 5, step 1)

**Context.** "Does crossing from static type A to B change the runtime representation?" was five separate bool predicates (`type_repr_differs` plus `scalar_numeric_`, `int_width_`, `flat_scalar_array_` and `anon_object_slot_repr_differs`); the rows of the main one were 15 anonymous `return true` sites in a 150-line cascade, and codegen's `compile_ir_coerce` re-derives what to DO from the same `(from_ty, to_ty)` in a second cascade. Nobody could list the conversions the compiler performs.

**Decision.** `lower/conv.rs` gives every row a name (`ConvKind`: `NumCast`, `IntResize`, `FlatArrayRestride`, `AnonObjectProject`, `SealedRecordBox`, `SealedRecordReproject`, `SealedArrayBox`, `NullableRecordBox/Project/Reproject`, `NamedNullableBox`, `SumReproject`, `NullableSumConv`, `FlatUnionBox`, `UnionBox`) and one function (`plan(from, to) -> Option<ConvKind>`, `None` = the value carries unchanged). The five old predicates are one-line queries on the five family functions. Behaviour is unchanged, enforced by `LIN_CONV_DRIFT=1`: every query is also answered by a frozen verbatim copy of the old bodies (`conv_legacy.rs`) and any disagreement panics (CI sets it for the stdlib/example runs and the IR snapshot gate). The benchmark LLVM IR (80 builds) and RAPTOR's are byte-identical.

**What the corpus exercises** (`LIN_CONV_TRACE=1`, over stdlib, examples, the test corpus, benchmarks and RAPTOR): of the emitted `Coerce` instructions, `UnionBox` (any concrete <-> `TaggedVal*`, both directions) is 31k, `IntResize` 5k, `FlatUnionBox` 1.6k, `SealedRecordBox` 144, `SumReproject` 133, `SealedArrayBox` 73, `SealedRecordReproject` 21, `NumCast` 8, `NullableRecordProject` 7, `NullableSumConv` 6, `NullableRecordBox` 1; 215 are `identity` (carry coerces, e.g. a record widened to `T | Null`: the stage-4 "same temp, different static type" cases). `UnionBox` is the row to split next (box vs unbox, per source kind) because it carries the ownership difference (fresh box vs borrowed payload).

**Not yet.** The table does not drive codegen and does not state ownership or cost. The next steps: split `UnionBox` into `Box`/`Unbox`, have lowering emit one explicit instruction per kind, and make codegen execute it without re-inspecting types; `Index`/`IndexSet`/`MakeObject`/`Push` are split the same way afterwards. Declaring a repr per temp at allocation (stage 4's remaining half) needs those explicit instructions, so it follows them.

## ADR-111: The conversion table states ownership, and codegen starts consulting it (simplification stage 5, step 2)

**Decision.** (1) `UnionBox` is split into `Box` (concrete -> `TaggedVal*`) and `Unbox` (`TaggedVal*` -> concrete), `FlatUnionBox`/`FlatUnionUnbox` likewise, and every row states what its result owns (`Ownership`: `Value` no reference, `Fresh` a new independent +1, `Borrowed` aliases the source's payload): `conv::convert(from, to) -> Option<ConvPlan { kind, result }>`. `Box` of a non-refcounted payload (scalar, `Null`, literal) is `Value` (cached box); `Unbox` is `Value` for scalars, `Borrowed` for a nullable narrowing (`X | Null -> X`) and plain heap payloads, `Fresh` for anything that is projected into a packed layout (sealed record/array, sum, map, nullable record, `as_flat` array). (2) The lowerer's per-site ownership decision in `coerce_to_slot_type_owning_bind` is cross-checked against the table; `LIN_CONV_TRACE=1` lists disagreements (`LIN_CONV_OWN`). Over stdlib/examples/RAPTOR/tests the only one was the leak below; the integration suite still shows record-projection mismatches (`SealedRecordBox`, `NullableRecordReproject`, `Unbox` to a sealed record: table `Fresh`, this site registers nothing, presumably because the caller registers) that are leads for the leak-count oracle, so this check reports and does not fail. (3) Codegen consults the table in the `Coerce` handler: the pure scalar kinds (`NumCast`, `IntResize`) are executed straight from it (`compile_numeric_convert`, extracted from the old cascade), the nested-array gate of the cascade is the table row `NestedArrayReproject` (with a `debug_assert` that the old condition and the table agree), and a checker fails (`LIN_CONV_DRIFT`) when the cascade changes a value for a crossing the table calls an identity (exempt: `Named -> sealed record`, where project-vs-forward depends on the source temp's repr, which a type-only table cannot state).

**Found by the checks.**
- *A leak.* Binding a value into a sum slot through a re-projection (a generic `Result<Int32, ?E>` call result bound as `Result<Int32, String>`: a boxed union or a `*SumNode` of another layout becomes a fresh `*SumNode`) did not register the result as owned: one node leaked per evaluation (`test_sum_reproject_bind_does_not_leak`: segfaults at the 60 MB cap on master, passes now). This is one of the leak shapes behind #290.
- *A hidden conversion.* Codegen re-coerced `T[]` -> `U[]` element-wise (`array_coerce_elementwise`) whenever `U` contained a packed record and `T != U`, a conversion the lowerer's predicates never named (12 occurrences in RAPTOR). It is now the row `NestedArrayReproject`, and `ty_contains_sealed` has one definition (`conv::contains_sealed`).

**Still pending.** The remaining kinds still run the repr-aware cascade, which needs the source temp's repr as well as the types; emitting one explicit instruction per kind, splitting `Index`/`IndexSet`/`MakeObject`/`Push`, and declaring a repr per temp at allocation (stage 4's second half, which needs the explicit instructions) follow. Also pre-existing and unrelated to the table: a repr-verifier panic on `match s has { "type": "success", value } ...` over a bound `Result<Int32, String>` (the verifier sees a `Boxed` operand where `FieldGet` requires `SumNode`), filed separately.

## ADR-112: Repr-aware conversions; the table is the ownership authority for conversion results (simplification stage 5, step 3)

**Source repr in the table.** Some conversions depend on what the source temp physically IS (a `*SumNode`, a raw nullable record pointer, a boxed value statically typed as a raw-pointer alias), not on the two static types. `conv::repr_conversions(src_repr, from, to)` returns, in order, the repr-dependent conversions (`ReprConv`: `NamedBoxedPassthrough`, `NullableSumSource`, `NullableSumTarget`, `NullableRecordSource`, `NullableRecordTarget`, `SumNodeSource`, `SumTarget`) whose static guard holds; this is the hand-ordered `if` chain at the top of `compile_ir_coerce_with_repr` as data. Codegen walks the list and runs one executor per kind (the old arm bodies, moved verbatim into `conv_*` methods); an executor may decline on the LLVM value's shape (`NamedBoxedPassthrough`, `NullableRecordTarget`), and the type-driven cascade (`compile_ir_coerce`) is the final fallback. The repr itself is the IR's (`func.repr`, ADR-109), so the decision is made from IR data. Output is byte-identical (80 benchmark builds, RAPTOR).

**Ownership mismatches resolved: the table is right.** The record-projection mismatches reported by the stage-5b cross-check were leaks: a conversion the table calls `Fresh` (an unsealed object, a `Json`/`AnyVal` element, or a re-laid-out nullable record projected into an independent +1 struct) was bound with no owner, one allocation per evaluation. Confirmed with the leak-count oracle on four shapes (`val p: Person = wide`, `val nx: T = arr[j]` from an `AnyVal`, `{v,s} | Null -> {s} | Null`, `{}` into a record with a nullable field: 1 live allocation per iteration, none after the fix) and fixed at the single place that decides: `coerce_to_slot_type_owning_bind` now registers any `Fresh` conversion result no earlier branch registered, taking the answer from `conv::convert` instead of adding a seventh ad-hoc branch. The same conversions as call arguments, return values, record fields and array elements were probed with the oracle and do not leak (their owners already register). Four capped-memory regression tests segfault/abort on master and pass here. The `LIN_CONV_OWN` cross-check now reports nothing over the corpus.

**Fuzzer.** The leak matrix was regenerated (`boundary_fuzz_leak_matrix`): the `P` row shrinks to `arr` (the other entries were already excluded from generation by `KNOWN_CRASHES`). No other #289-#292 skip entry changes.

**Not done.** Lowering still emits `Coerce` and does not declare a repr per temp at allocation: the declared repr is computed by the repr pass from the producer (ADR-109), the conversion kinds are derived from types and that repr at codegen time, and one `Instruction` per kind would add a variant every IR pass has to understand without removing a decision. `Index`/`IndexSet`/`MakeObject`/`Push` are not split. #302 is diagnosed (an `if` merge of two raw boxed generic call results is not coerced to the eligible sum merge type) but not fixed.

## ADR-113: A boxed branch value merging into a sum type is re-projected (#302) (simplification stage 5, step 4)

**Context.** `coerce_if_branch` forwarded (or cloned) any union-typed branch value into any union-typed merge, because `is_union_ty` is true for an eligible sum as well as for a boxed union. For `val r: Result<Int32, String> = if c then ok(i) else err("bad")` the branches are the raw boxed generic call results (`Result<Int32, ?E>`, `Result<?T, String>`) and the merge type is an eligible sum, physically a `*SumNode`. No conversion was emitted, the phi's carry class joined two `Boxed` seeds and resolved `Boxed`, and a consumer that reads the merge as a SumNode (`match ... has`) tripped the repr verifier (#302; in a release build a miscompile); the un-verified form also leaked 5 allocations per evaluation.

**Decision.** A union branch value that is not an eligible sum, merging into an eligible sum result, takes the conversion the table names `SumReproject` (result `Fresh`): `coerce_to_slot_type` projects it into a fresh `*SumNode` the merge owns, the source box stays with its branch scope. The same rule covers `match` merges (they use `coerce_if_branch`). Regression tests: the #302 program, and a capped-memory leak test (aborts on master).

**The boxed-ABI wrapper (found by the existing suite).** With the merge fixed, `test_sumunion_generic_and_then_direct_return` crashed: `checkPos` (declared `Result<Int32, String>`) now returns a real `*SumNode`, and `boxed_abi_wrapper_full` passed a sum-typed return through as "already a `TaggedVal*`" (`is_union_type` is true for a sum in codegen). That only worked while the body happened to return a box. The wrapper now materialises a sum-typed return to a boxed map and drops the body's +1 on the node, like it already does for a nullable record. Six sum benchmarks (`micro_sum_*`, `sum_nullable_*`) therefore gain a few instructions in those wrappers (a dead path in all of them: A/B unchanged within noise, min of 9).

**Index / IndexSet / MakeObject / Push.** Surveyed, not converted. `compile_ir_index` (1000 lines) and `compile_ir_index_set` dispatch on receiver repr, receiver type, key type and the LLVM value's shape in one interleaved cascade whose arms share locals computed along the way (the unboxed container pointer, the unboxed key), so unlike `compile_ir_coerce_with_repr` they cannot be turned into an ordered guard list plus verbatim-moved executors; doing it needs the split the original plan describes (representation-specific instructions with fixed result repr and ownership), not another table in front of the cascade. That belongs with stage 8 (one slot representation, which removes most of the arms) rather than before it.

## ADR-114: Captured-`var` cells are refcounted; closure captures of Map/Iterator are released (simplification stage 6, step 1)

**Context.** Stage 6 makes ownership an IR property. The first source of truth is the leak-count oracle (`boundary_fuzz_leak_matrix`, #290); this step removes the leak shapes that were not RC-convention questions but "a +1 nobody owns".

**Decision.**
1. *Cells are refcounted.* A heap `var` cell (`MakeCell`, `stack: false`) is `[u32 rc | u32 size | drop_fn | value]`, the IR/codegen pointer pointing at the value (16 bytes in) so `CellGet`/`CellSet` are unchanged; stack cells are unchanged. `lin_cell_alloc(size, drop_fn)` starts at rc 1 (the creating function); `FreeCell` drops that reference (`lin_cell_release`); a closure that may outlive its creator (anything not a synchronous combinator callback, `safe_callback_depth == 0`) takes its own reference when built (`CaptureRelease::Cell`, code 9, `lin_cell_retain` in `make_closure_struct_desc_caps`) and drops it in `lin_closure_release`. The last owner runs the per-type drop glue (`Codegen::cell_drop_fn`, an internal function per cell type that calls `emit_release`) and frees the allocation. This removes the `escaping_cells` analysis: a cell captured by an escaping closure used to be leaked outright ("sound, but leaks"), now it lives exactly as long as its last user. A closure capturing a cell is not transferable across threads (`env_is_transferable` returns false; `async` thunks already cannot capture `var`s).
2. *`Map` and `Iterator` captures are released.* They were `Retain`ed into the closure env but fell through the capture-kind match to `CaptureRelease::None`, so the env never dropped them. A `Map` is a `LinMap` (kind `Object`), an `Iterator` is released as an array.
3. *Nullable-record `if`/`match` merges own their result.* `coerce_if_branch` for an `R | Null` result (R a sealed record) now follows the nullable-sum rule: transfer the branch's +1 if the branch scope owns it, else retain; the merge reports `owned`. It used to fall into the concrete arm, whose `is_rc_type` excludes nullable records, so the merge was not registered and the branch's +1 was orphaned.
4. *Boxed closure results re-projected into a sum are owned by the call site*, and a captured nullable record (`R | Null`) is released by its env (`CaptureRelease::Sealed`, null-safe): both were retained/produced but never registered/released.
5. *Heap-accumulator `reduce` moves only the read's reference.* `unregister_owned(init)` removed every registration of the temp, including the `val` binding's own; `unregister_owned_once` removes the one the read added.

**Effect on the fuzz leak matrix** (`KNOWN_LEAKS`): from 14 types / 38 (type, crossing) pairs to 6 types / 9 pairs. Every `capvar` and `closure` entry is gone, as are `E`, `N`, `{String: Int32}` `reduce`/`closure`, `P | Null` `if`/`closure`. Still leaking (the IR looks balanced on paper, so the leak is a convention mismatch between `Index`/`Push` and the combinator inlines, not yet diagnosed): `map`/`filter`/`reduce` over `P`/`P | Null`/`E | Null`/`P[]`/`{String: P}` elements, `P` via `arr`, `{String: Int32}` via `map`.

**Review follow-ups.**
- *Safe-callback context is per closure.* `safe_callback_depth` described the OUTER callback but stayed set while its body was lowered, so a closure nested in a non-inlined combinator callback and returned (`[1].map(x => () => t)`) captured its cell borrow-only (`None`) and read freed memory, and looked thread-transferable. `lower_function_expr_with_id` now zeroes it for the body and restores it for the closure's own capture decisions.
- *Debug builds.* The cell drop glue is emitted with a fresh `Builder` (no `DILocation`; save/restoring the current location is unsound when none is set yet). Separately, a function body's first instructions inherited the previous function's `DILocation` (any closure with captures failed `lin build --debug` on master, e.g. the `EnvCapture` GEPs): the location is now unset at each function start.
- *Kind/capture pairing.* Codegen zips captures with their release kinds before dropping a capture whose temp is missing, so the descriptor and env slots cannot shift.
- *Known leak: a closure stored in the `var` it captures* (`var f = ...; f = k => ... f(k - 1)`) is a cycle (cell -> closure -> env -> cell) that refcounting cannot free; it leaked before (every escaping cell did) and still does. Pinned by the ignored test `test_recursive_closure_through_captured_var_does_not_leak`. Fixing it needs a weak env-to-own-cell reference or cycle-aware capture; deferred.

**Not done.** Cells created in a non-entry block (loop/branch bodies) are still never `FreeCell`ed (no dominating exit); registering a cell in the scope-owned set would close that. The per-parameter callback convention, the exact verifier and the insertion pass are the next steps of stage 6.

## ADR-115: Per-repetition leak oracle, #292 root cause, and the callback-parameter convention analysis (simplification stage 6, step 2)

**Leak oracle measures growth, not absolute counts.** The boundary fuzzer's oracle 5 compared live allocations of the chain program against the chain-free one after ONE evaluation, so a one-time lazy initialisation (a sealed-array descriptor, an interned literal) read as a leak (`P` via `arr` was one). Programs now repeat every chain `length(args())` times (1 without arguments); oracle 5 runs the same binary with 1 and with 4 repetitions and compares the *difference* between chain and chain-free (`growth`). A real leak scales with the repetition count; one-time state cancels. The same change made a latent crash visible: running a chain more than once heap-corrupted `E[]` via `filter`.

**#292 (segfault when two fine functions run in one program).** `[xs].filter(..)` over an array of sum-typed arrays goes through the boxed fallback, and `array_coerce_elementwise` re-projects each element. It decided "fresh +1, release the element box in full" vs "alias, free only the box shell" with `ty_contains_sealed(inner_to)`, which is true for `E[]` (a sum's variants are sealed records) even though unboxing an `E[]` is a bare `unbox_ptr` alias: the inner array was released twice per element. Only a sealed-RECORD array target (`sealed_array_elem`) is projected. Fixes the #292 repro and the `E[]` via `filter` fuzz crash (it hid behind "state left by `c0`": the corruption needed a second evaluation).

**`P[]` via `reduce`.** The boxed-accumulator `reduce` exit handled sealed-record, flat-array, sum and plain-rc results but not a sealed-record ARRAY result, which is projected out of the phi's box as a fresh +1 (`sealed_array_project_owned`): neither it nor the box was released.

**Callback-parameter convention (decision 6): inferred, not yet consumed.** `lin_ir::param_conv::infer_callback_conventions` classifies every function-typed parameter of a top-level function as `Borrow` (only called, or passed to a call-scoped intrinsic or to a same-module function whose matching parameter is `Borrow`, or captured by a closure that is itself such an argument; optimistic fixpoint over the module) or `Own` (anything else: stored, returned, rebound, captured by a surviving closure, handed to a consuming intrinsic). `LIN_DUMP_CALLBACK_CONV=1` prints it per imported module. Pinned by `test_callback_param_conventions_for_stdlib_sites`: the callback-keeping sites (`event.on/once/bus/emitter`, `async.async/retry/poolAsync/worker`, `iter.iter`, `iter.map/filter`) are `own`; `for/reduce/find/some/every`, `array.sort/findIndex`, `async.withLock` are `borrow`. `map`/`filter` stay `own` because `lin_map`/`lin_filter` serve Array (call-scoped) and Stream (the callback is captured by a lazy stream) receivers in one intrinsic.

*Why the lowering does not consume it yet.* Today every function-typed argument is retained by the caller and the callee releases its initial reference at scope exit (`retain_call_arg`, the param scope in `lower_function_expr_with_id`). Every READ of the parameter takes its own reference (owning reads), so the callee never actually moves the initial reference except by returning the parameter itself; "Own" is therefore a retain-vs-move optimisation, not a safety requirement, and the real payoff of `Borrow` is dropping one retain/release pair per call. Flipping it is an ABI change: indirect calls (a function used as a value, boxed-ABI wrappers) and cross-module calls do not know the callee's convention, and a self-tail-call loop transfers argument ownership across the jump. A per-parameter convention therefore needs the convention in the function's signature (module signature cache, wrappers releasing borrowed arguments) and TCO treating transferred parameters as `Own`; it belongs with the insertion pass (stage 9), where retain/release placement is the pass's job and not 150 hand-placed sites'. The analysis and its test set are in place so that step is a mechanical consumer.

**The rest of #290 (the matrix is now empty).** Each remaining shape was an owned-vs-borrowed disagreement at one conversion, found by diffing the IR's acquire/release counts per allocation:
- `lin_box_record` (a sealed record, `R | Null`, and a nullable sum's independent box) RETAINS, unlike a string/array/map box that takes over `val`'s +1: `push_output` released the box but never the pushed element's own reference (one record or node per `map` element). It now releases `val` too for those types; the boxed `reduce` init takes the box itself as the phi's reference for them (not `CloneBox` + `FreeBoxShell`, which stranded the box's retain).
- The boxed `reduce` exit registers and releases for `R | Null` / `S | Null` results (like the `P[]` case above).
- A union narrowed to a sealed-record ARRAY (`m[k] ?? v` over `{ String: P[] }`) is a fresh +1 projection like a narrowed sealed record: the narrowed read registered it AND retained it.
- `M | Null` -> `M` for a typed map went through `lin_to_map`, which retains, plus the narrowed read's own retain (both maps leaked per read). The table already says a null-narrowing `Unbox` is `Borrowed`; codegen now does a bare payload unbox for a `TAG_MAP` box. A box holding a sealed record (`TAG_RECORD`, an `AnyVal` that was a packed struct) is still materialised by `lin_to_map` (a bare unbox would read the struct as a `LinMap`; found in review, `test_map_null_narrowing_of_boxed_record_materialises_a_map`); that rare shape keeps its one pre-existing unreleased map per read.
- `array_coerce_elementwise` treated a MAP element target as an alias although it goes through `lin_to_map` (retaining): the element box must be released in full.

**Not done.** The exact verifier (stage 6 layer 2) did not fit. What the investigation showed is what it would have to check: every one of the shapes above was a conversion whose result ownership (`Fresh`/`Borrowed`) the lowerer, codegen and runtime did not agree on, found only by counting acquire/release pairs per allocation by hand. The next verifier step is to make that count mechanical: an IR-level per-temp balance that includes the codegen-internal retains the table now states (`Unbox`/`Box` rows), failing the build on a disagreement instead of waiting for the oracle.

## ADR-116: The exact ownership verifier (`LIN_VERIFY_RC=exact`) and what it found (simplification stage 6, step 3)

**Context.** ADR-115 ended with "make the acquire/release count mechanical". `rc_verify` (the older verifier) is deliberately under-approximate: any pass of an owned value to a call, container or closure "escapes" it and ends checking, and only unambiguous owning producers are tracked. Every leak the leak oracle found in stage 6 was a disagreement between two places about who owns a conversion result or a container slot, which that verifier cannot see by construction.

**Decision.** `lin_ir::rc_exact` models, per alias class of temps, how many references the function holds, as an integer, along every path (forward dataflow to a fixpoint, joins that keep disagreements as `Conflict`):

- *Producers state what they give.* A call result, a `Make*`, a `CloneBox`, an `Own` intrinsic result (`intrinsic_conventions`) and a conversion the table (`conv::convert`) calls `Fresh` give `Held(1)`; a field/element/capture/global/cell read, a parameter, a `Borrowed` conversion result give `View(0)` (a function-typed parameter is `Held(1)`: the callee releases it). `Retain`/`Release` add and remove one.
- *Consuming uses take one reference:* `Return`, a container/closure/cell/global store, an `Own` intrinsic parameter, a function-typed argument of a Lin function, a few named runtime symbols (`lin_strbuf_push_owned`, `lin_strbuf_finish`). A consume or release of a value the function holds nothing for is reported (`exact-consume-unowned`, `exact-release-unowned`), a value that reaches a normal exit still holding references is a leak (`exact-leak`, also for a temp redefined in a loop before it was released), a read after the last release is `exact-use-after-release`, a count that differs between merging paths and is then used is `exact-path-dependent`.
- *Across functions.* A callee returns an owned reference and a caller treats a call result as owned, so checking every `Return` against the held count, together with the function-typed-parameter rule above, checks the convention on both sides of every call without a whole-program pass.
- *Codegen-internal acquisitions are named.* `Box` of a refcounted payload either takes over the caller's reference or aliases it, decided only by whether the box is later released in full or freed as a shell: the model keeps the payload out of the count at the `Box` and tracks the box itself. An unbox that aliases the payload of an owned box becomes `Alias(box, n)`: if the box's shell is freed alone the payload reference moves to the alias, if the box is released in full the alias becomes a plain view. A union value copied into an array slot leaves its 16-byte shell with the caller (`Shell`, which must be freed). `lin_array_set`/array literals move a union element, record/map literals and `Push` of a packed record retain, a mutable module slot takes over, an immutable one retains, `Worker` retains its callbacks, `freeze` returns an immortal pointer.

`LIN_VERIFY_RC=exact` reports and fails the build; `exact-report` only reports; `LIN_VERIFY_RC_DUMP=<fn>` dumps the function's IR, `LIN_RC_EXACT_TRACE=<fn>` the per-block entry states, `LIN_VERIFY_RC_COVERAGE=1` how many refcounted temp classes the model tracks (about 43% over `stdlib/`: whatever it does not model is absent from the state, so a gap lowers coverage and never produces a report).

**Not modelled** (so not checked): `*SumNode` values (sums, nullable sums, named-nullables) and conversions into and out of them, literal strings (immortal), flat `Scalar | Null` boxes and boxes of scalars (cached), the box/payload split of a `Box` conversion beyond the above, `TailCall` slot transfers (treated as a lenient hand-off), cells. These are the next extensions; the sum conventions in particular are where the findings below that are left open live.

**Findings, fixed here (each pinned by a capped-memory regression test that fails on master).**
- *`xs.map(f => f["message"])` over `AnyVal`* (any `map` whose callback returns a union): the retaining push left the callback's +1 box with the loop, one box per element. `release_pushed_union_result`.
- *`max`/`min` (any inline `reduce` with a scalar accumulator over a union element)*: the element box from `lin_array_get_tagged` and the boxed body result unboxed to the scalar accumulator were never freed (two boxes per element). The scalar-accumulator path now does what the heap-accumulator path already did.
- *`iter`/`iterOf`*: the state box, the next-state box and the pushed item box leaked per element.
- *`[mk(), mk()]: AnyVal[]`*: the array literal copies each box into its slot and the source shell of a fresh union element was never freed.
- *`val [k, v] = pair`* with a union `v`: the fresh box read out of the tuple had no owner (statement form only: registering it in a match arm's pattern bindings released it before the arm's result was unboxed, a use-after-free caught by the ASan suite on `test_tuple_arity_arms_exhaustive_run`, so the match-arm form is left open).
- *`x is T` / `x has {..}` over a concrete value*, *`match x is "lit"` over a boxed scrutinee*, *`fromJson(literal)`*: the transient box built to run the test or the decode was never freed.

**Table bug fixed.** `Unbox` of a union to a packed record / record array / sum that is a member of the source union (`Date | Error -> Date`) was classified `Borrowed` by the nullable-narrowing rule that came first in `ConvKind::ownership`; the runtime projects a new value, so it is `Fresh`. Sealed targets are now checked before narrowing.

**Findings left open (triaged in `rc_exact::KNOWN_FINDINGS`; the entries print as `known:` and do not fail the gate; remove an entry when its cause is fixed).**
- *A generic `Result` combinator* (`mapOk`/`andThen` in `crates/lin/tests/mono_pattern_slots/outcome.lin`): the boxed generic call result re-projected into a `*SumNode` merge is never released, 5 allocations per evaluation on the leak-count runtime (this test program: 10 per `once()` with one success and one failure).
- *`match parsed is Failure => parsed`* over a nested-union `Result` (`examples/calc` `evalAst`): the narrowed projection is not released, 3 allocations per call.
- *An `AnyVal` argument converted to a flat-array parameter* (`UInt8[]`, `Int32[]`): `lin_array_as_flat` returns a retained alias or a fresh copy and nobody releases it, one array per call (`stdlib/encoding.test.lin` `bytesStr`, `examples/processes` `applyDefaults`/`validate`). Registering it for release, the obvious fix (tried, reverted), makes `withLock(box, a => push(a, 1))` lose updates ("shared withLock mutates in place" in `stdlib/async.test.lin` returns 1, not 3): some other path relies on the extra reference. This needs its own investigation and is the most important open item here. **Fixed since by #312 and #315** (the argument is now released; see ADR-117 for the copy semantics of the conversion), so this entry no longer applies and its `KNOWN_FINDINGS` entries were removed.
- Two shapes in `examples/web-server` routing (`solve`, `reconstructPath`: a loop-carried merge and a count that differs between paths) and one `null-test` closure that were not reduced to reproducers.
- RAPTOR (`LIN_VERIFY_RC=exact-report`, not gated in CI): 26 findings over the typed port, mostly packed-record maps and arrays (stores into a record map, `addStopTimes`, `searchDay`), not yet triaged.

**Effects.** `stdlib/`, `examples/` and `crates/lin/tests/` are clean under `LIN_VERIFY_RC=exact` (CI runs it next to `strict`); the unit tests (`lin_ir::rc_exact::tests`) pin leak, over-release, borrowed return, use after release, a one-arm release, a phi move, the function-parameter rule and a stored element.


## ADR-117: Narrowing an `AnyVal` to a flat-array parameter of a different element kind is a converted copy (#313)

**Decision.** Passing an `AnyVal` to a parameter typed as a flat scalar array (`Int32[]`, `UInt8[]`, `Float64[]`, ...) goes through `lin_array_as_flat`. When the runtime array already has the target element kind it is the same array (an alias, +1 reference). When it does not (a tagged array such as a parsed `[1, 2, 3]`, or a flat array of another kind) the result is a converted COPY. Writes the callee makes through that parameter (`push`, element stores, a `lin_tcp_recv`-style buffer fill) land in the copy and do not reach the caller. To mutate a shared array, give it the element type at its source (`val buf: UInt8[] = ...`), or use an `AnyVal[]` / generic `<T>` parameter, which alias the original.

**Rejected: convert the array in place.** Tried in #316 (swap the flat buffer into the source's header). It is unsound:
- Other holders of the same header that are statically `AnyVal[]` or a fixed tuple read the 16-byte tagged stride with no `elem_tag` check, so after the retag their reads run past the end of the buffer.
- It is lossy and permanent: a read-only callee changes the caller's values (`Float64[]` turns ints into floats, `UInt8[]` turns `[300]` into `[44]`), and later dynamic pushes of other types or a call through a different typed view then fault.
- `fromJson<Float64[]>(j)` would alias and mutate its own input.

**Also rejected.** Writing the converted array back into the box (it has the same stale-holder problem), and a checker error (too many legitimate read-only uses). A checker warning for an `AnyVal` argument flowing into a parameter the callee mutates was not added: it needs a callee mutation analysis that is not cheap or precise enough to avoid noise.

**Spec.** Documented in the assignability rules (SPECIFICATION.md, next to the invariance rule for numeric element types). Pinned by `test_anyval_tagged_array_to_flat_param_is_a_converted_copy` and `..._frozen_and_shared_copy`.

## ADR-118: Total sealing: every named record is a packed struct (tagged slots), records alias through dynamic slots, containers are invariant (simplification stage 7, step 1)

**Context.** `Type::sealed_fields` admitted a field only if it was a scalar, a `String`, an array, a map, a nested sealed record or a sum pointer. A named record with any other field (`String | Null`, `Int32 | Null`, `T[] | Null`, a function type, `AnyVal`, a heterogeneous union, an opaque handle) failed the gate and silently fell back to a string-keyed `LinMap`: a hash lookup per field read, no constant-offset load, and a second set of representation rules (the unsealed paths, `BoxedArrayFieldGet`, `sealed_repr_differs`, the `Index` tag dispatch). The spec (section 5.9.1) already said a sealed record is always a flat packed struct; maintainer decision 1 (2026-12-03) called the fallback a gap.

**Decision.** One new field class, the **tagged slot**: a 16-byte inline `TaggedVal { tag, pad, payload }`, 8-aligned, in a packed record. `Type::is_sealed_tagged_field` (`lin-check/src/types.rs`) accepts every field type that is not already a scalar or a pointer slot: any other union, `AnyVal`, `Null`, function types, `Shared`/`Stream`/`Promise`/`Opaque` handles, and an anonymous nested record (which stays a `LinMap` held in the slot as `TAG_MAP`). It rejects a type that mentions a generic type variable or a `Named` cycle-breaker (an erased generic body must read the layout the specialised caller wrote; a `Named` hides the physical form), so those records keep their boxed form until specialised, and `Iterator` (a raw array pointer, not a boxed value). `is_sealed_field` is `legacy || tagged`; `is_sealed_field_legacy` (scalar and pointer slots only) stays the gate of the sum-node variant payload, because a `SumNode` has no tagged-slot support.

- *Runtime.* `KIND_TAGGED = 6` (heap descriptor) and `NKIND_TAGGED = 17` (named descriptor, size 16 align 8). Every descriptor walk handles it BY TAG instead of loading a pointer: drop, payload retain (array element copies), freeze, thread transfer (`transfer_clone_value`), boxed read (`box_field_value` -> `lin_tagged_slot_read`), `pack_named_payload` (`lin_tagged_slot_set`). A zeroed slot is `TAG_NULL`, so `lin_sealed_alloc`'s zeroing makes every nullable field `null`. `lin_tagged_slot_read` (a fresh +1 box; small ints and booleans come from the cached boxes, no allocation) and `lin_tagged_slot_set` (retain the new payload, release the old one) are the only new entry points. I chose an inline slot over a pointer-to-box slot because a bitwise copy of a record payload (a 0xFE element, `clone_sealed`) then needs no per-field special case beyond retain-by-tag, and a write allocates nothing.
- *Reads.* The slot's address IS a borrowed `TaggedVal*`, exactly what `lin_map_get` used to return for the same field, so the lowerer keeps its existing owning-read trichotomy (`own_for_read`: `CloneBox` for a boxed union, `Retain` for a concrete heap value, nothing for a scalar) and codegen's `tagged_slot_read_as` projects into the packed form the result type implies (a record, record array, sum, nullable sum or nullable record is a fresh +1, registered owned by `own_tagged_field_read`). A hash lookup becomes a constant-offset address.
- *Writes.* `emit_tagged_slot_store` stores through `lin_tagged_slot_set` (the value stays borrowed), except a concrete scalar, `String`, array or map, which is written inline (constant tag, payload store, inline retain of a heap payload before the old payload is released, and an out-of-line `lin_tagged_payload_release` only when the old tag is a heap tag; no shell is allocated): a packed record is boxed by pointer (`lin_box_record`), a keep-packed `*SumNode` by `lin_box_sumnode`, a boxed union as is, a scalar via a scratch `TaggedVal`.
- *Literals and projection.* A literal checked against a sealed expected type records the EXPECTED type of a tagged field (as it already did for a pointer field), so `{ "parents": true }` for `{ "parents": Boolean | Null }` builds the declared layout. A source record that omitted a nullable field (`{ "delimiter": ";" }` for a record whose other fields are `T | Null`) projects the omitted field as `null`. A sealed-to-sealed projection frees the transient box a scalar-to-tagged conversion makes.
- *Arrays.* A record with tagged fields is array-packable (`is_sealed_array_field_packable`): `Row[]` is a pointer-backed 0xFD array and `rows[i]` is the shared record, not a copy.
- *Aliasing (#291).* A boxed `TAG_RECORD` whose named descriptor IS the target's is retained instead of projected (`sealed_project_from_hint`, and the 0xFD push/set of `lin_push_dyn`/`lin_array_set` through `named_desc_same`); a typed map holding records of exactly that record type (`{ String: P }`, `m[k] = p`, a map literal) stores the record by pointer (`box_for_slot`, `lin_box_record`); an indirect call returning a packed record gets the same boxed-ABI bridge the sum and nullable-record results already had, which also frees the closure's result box (it leaked one shell and one reference per call). A value whose layout differs (width subtyping, a reordered shape, a descriptor built at run time) is still projected: **widening a record copies it** (decision 3). A record headed for a sum or an anonymous-object slot keeps the materialized-map form: those read it back as a map.
- *Also fixed here.* `val { a, ...rest } = packedRecord` read the struct as a map header (a crash on master): the rest source is materialized to a transient map first. A `T | Null` record parameter given `{}` leaked the fresh projection. `ms.map(m => m["tagged"])` over a packed array leaked the callback's box per element (the in-place packed-view path skipped `release_pushed_union_result`).

**Not done in this step** (decision 2, next): un-annotated and anonymous record types are still unsealed maps, so a record stored in an anonymous record field is still copied (the fuzzer's `rec` crossing; #289 and the rest of #291).

**Containers are invariant (decision 4).** `T[]` is no longer assignable to `AnyVal[]` and `{ K: T }` no longer to `{ K: AnyVal }` for a non-fresh value (`compat::concrete_into_anyval`); a fresh literal adopts the expected element type before the comparison (a function body that is an array literal is now checked against a declared `AnyVal[]` return), the whole container may still be passed where `AnyVal` is expected, and an element type still being inferred, a generic parameter and the empty array's `Never` are exempt. Code that accepts any array takes `<T>(xs: T[])`. `std/test` names its element type (`export type Assertion = AnyVal`, `body: () => Assertion[]`); a generic `test<A>` was tried and rejected, because inference of `A` fails for a body that returns `[]` or a heterogeneous array.

**Visible changes.** A packed record prints, serialises and compares its declared fields in declaration order; a nullable field omitted from a literal prints as `null` (a map-backed record printed only the keys it had, in literal order); `test_recursive_record_nullable_sibling_field_181` pinned the old output and was updated. A record stored in a typed map is the same record, so `m["k"]["x"] = 5` writes through and a mutation of the original is visible through the map (`test_materialize_nullable_nested_record_copy_semantics`, `test_map_and_array_record_element_writes_still_compile` were updated).

**Review fixes (#314).** (1) A record goes into a typed map by pointer only when its layout is EXACTLY the value record's (`box_for_slot`, the map-literal lowering); a wider or reordered record is materialized. (2) One layout-aware equality, `Type::same_layout` / `Type::layout_eq` (same names in the same order, per field the same slot class: a packed nested record is an 8-byte pointer slot, an unsealed one a 16-byte tagged slot), replaces `Type ==` / `IndexMap ==` in every "same layout" decision (conversion table and its frozen legacy twin, `sealed_repr_differs`, the nullable-record coerce sites). (3) A `TAG_RECORD` whose descriptor is not the target's is projected BY NAME (the const-offset hint path assumed the boxed record had the hint's layout, which `j is R` over a wider record violates); a box read by name for a tagged field is typed `AnyVal`, never as the field type. (4) `pack_named_payload` initialises a tagged slot (`lin_tagged_slot_init`); it used `lin_tagged_slot_set`, which releases the previous contents (a wild free on an uninitialised 0xFE push slot, a double release after `lin_array_set`). (5) A nested record materialized into an unsealed tagged slot during a sealed-to-sealed projection is released after the copy. (6) `AnyVal[]` pushes its expected type into `if`/`match` tails like any other element type, so `(f): AnyVal[] => if f then [1] else [2]` keeps working. (7) `Iterator` is not a tagged field. (8) A closure inside a transferred value (a record's function field) is deep-copied (`clone_closure`), not passed through by pointer. (9) The alias test falls back to a content compare of the descriptors when the pointers differ (`lin_named_desc_same`), as the runtime already did.

**Second review fixes (#314).** (1) The by-name readers `lin_record_read_i64` / `lin_record_read_ptr_retain` decode a tagged SOURCE slot by tag (they returned 0 / null, so `length(b["name"])` crashed after `j is B` over a record whose `name` is `String | Null`). (2) Every tagged field shares one `NKIND`, so the named descriptor's cache key now includes a hash of each tagged field's static type (`AnyVal`, `Int32 | Null` and a function field no longer share a descriptor), and `named_desc_same` never proves two tagged rows equal by content: records that differ only in a tagged field's type are copied, not aliased. (3) A captured `var` cell IS emitted as `CAP_CELL` (the lowerer does so whenever the closure is not a synchronous callback), and a record-held closure that captures one faults on transfer with a clear message; the test pins it. (4) A boxed record stored into an anonymous (unsealed-object) tagged slot is normalised to a map first (`lin_union_force_to_map`), because that slot is read back as a `LinMap`. (5) **Rule for a closure inside a transferred value:** it is deep-copied, and it faults (`cannot cross a thread boundary`) if ANY capture is not a plain deep copy: a mutable `var` cell or a MOVED resource (`Stream`). A moved capture is only sound for the spawned thunk's OWN env (the source gives it up); a nested closure lives next to its original and would be released twice. (6) `std/yaml` `stringifyAll` is generic (`<T>(values: T[])`); the audit of the other stdlib exports found no other `AnyVal[]` / `{ K: AnyVal }` parameter that a typed, non-fresh argument could not reach.

**Layout.** `[rc|size|heap_desc|named_desc|fields...]` unchanged; the field slot table gains `tagged: 16 bytes, align 8`. Descriptor kinds 1..5 keep their meaning.

## ADR-119 (addendum to ADR-109): mixed-width scalar phis get an explicit cast (#299)

The fused `range(a, b).for(f)` loop feeds its `Int32` counter phi with the start bound. The lowerer's `coerce_to_slot_type` emits no `Coerce` for `UInt32 -> Int32` (same bit width), so the phi's carry class held a `UInt32` and an `Int32` producer and `repr::join` demoted it to `Boxed(Opaque)`. `lower_range_for` now uses `coerce_scalar_exact`, which emits an explicit (machine-level no-op) `Coerce` between any two different numeric scalar types, exactly the conversion the old implicit widening performed (the checker already accepted the argument, the counter is `Int32`). The `declared_violations` exemption for mixed-width classes is removed; over stdlib, examples, the test corpus and every benchmark (RAPTOR included) no class mixes scalar reprs any more.
## ADR-120: An entry module that a dependency imports back is one compiled module (#298)

**Context.** `lin build main.lin` where a dependency `b` imports `./main` back (a supported cycle) compiled the entry twice: as the main module (unmangled symbols, init in `main`, `val`/`var` module globals) and again as an ordinary import (`__main_<hash>_fromA`, `val`s recomputed per read through `__val` wrappers, a separate `var` global behind its own init guard). Init side effects of exported `val`s ran twice and a `var` mutated through one path was invisible to the other.

**Decision.** `check_front_end` returns the entry's own canonical key. When `import_order` contains it, `compile` skips the import-style compile of that key, and lowers the entry with `lower_entry_module_with_imports(.., Some(key))`: (1) its top-level functions (not cross-module specialisations) are named `{module_key}_{name}`, the symbols the cycle members' `Named` calls already target (default-fill adapters follow); (2) every top-level non-function `val` with a module global gets a `{module_key}_{name}__val` wrapper that reads that global; (3) the monomorphizer keeps every generic original, as for an import, so an importer's boxed call resolves. Importers therefore call the entry's own functions, which read and write the entry's own globals: one init (in `main`), one `var`. Nothing changes for programs where no dependency imports the entry.

**Lazy init (review).** Reading an entry `val`/`var`/destructuring before `main` has run its definition used to work (an import recomputed the value) and must not become a null read. Every entry top-level definition that lives in module globals (a `val`, a `var` that is not a heap cell, a `val { .. } = ..` / `val [..] = ..`, registering every slot it binds) has a once-guarded init function `{module_key}__entry_init_{stmt}`: `if done { return }; if lin_entry_begin(id) == 0 { return }; <definition>; done = true; lin_entry_end(id)`. `main` calls it where it reaches the definition (so source order is unchanged when nothing reads early), and every read or write of one of those globals from anywhere (an entry function, a wrapper, a closure) first calls it, a no-op once done. `lin_entry_begin` (`lin-runtime/src/entry_once.rs`) takes a lock only on the slow path and gives the three states: the definition runs exactly once across threads, the SAME thread re-entering it while it runs gets the partly initialised global (a self-referencing definition through a cycle, as before), and ANOTHER thread waits until it is done. The fast-path `done` flag is a plain global (correct under x86 TSO; the slow path is fully synchronised).

**Reads from importers are borrowed (review).** The importer of the entry reads each entry `val` through `{module_key}_{name}__valref`, which returns the entry's own global BORROWED (no retain, nothing for the caller to release, no copy), and the importer's lowering treats the result as a borrowed reference (an `import_val_borrowed` slot): an `Index`/`FieldGet` base reads through it directly, anything that needs ownership takes the normal retain-on-escape (`own_for_read`). This is the same rule a main-module closure uses for a global (the entry global lives for the program and a `val` is never reassigned), and it replaces the earlier per-read deep copy, which still raced for records/sums and copied a whole array per read. An owned `{module_key}_{name}__val` is also emitted for code re-homed from the entry by a cross-module generic. `rc_exact` does not count a `__valref` call result as an owned reference. Importers cannot read an entry `var` (not importable); its reads inside entry functions are the entry's own.

**Still true (not new):** a read that needs an owned reference (a string stored into an array, say) retains the shared global's refcount with a non-atomic increment; this is the same exposure a main-module thunk has when it stores a global, and is masked or elided by `rc_elide`/LLVM in the common read-only shapes the tests cover.

**Addendum: every imported module's `val`s use the same model (#581, #649).** A top-level non-function `val` of ANY imported module (including one of function type built by a call, `export val add1 = makeAdder(1)`) is one module global initialised once by a per-definition once-guarded init function (`lin_entry_begin`/`lin_entry_end`, keyed by a 64-bit hash of module key and statement index so ids are unique program-wide). Imported `var`s and top-level destructurings use the same guard, replacing the unlocked boolean var-init flag. Initialisation stays lazy per definition, so import cycles see what they did before. Importers read every `val` through `__valref` (borrowed); the checker records per export whether it is a value rather than a function declaration (`ModuleSignature::value_exports` -> `ImportSlot::is_value`), so a function-typed value is not mistaken for a function symbol. A `replace`d value export keeps an owned `{sym}__val` mock (evaluated per read), and the exporting module's own reads of it route to that mock. Observable change: initialiser side effects run once and a closure value's state is shared by every importer.

## ADR-121: Anonymous and un-annotated record types are packed structs (simplification stage 7, step 2)

**Context.** ADR-118 packed every NAMED record; an anonymous record type (`{ "f": P }`, `{ "x": Int32 }[]`) and every un-annotated literal (`val r = { "id": 1 }`) was still an unsealed `LinMap`. A record stored into an anonymous record field was therefore copied (the fuzzer's `rec` crossing, #291) and a `P | Null` stored there crashed (#289).

**Decision.** `Type::object_sealing` seals an anonymous record whose fields all have a slot kind (every field type does after ADR-118, except a field mentioning a generic parameter or a `Named` cycle-breaker, which keeps the legacy form until `substitute` seals it). It is applied to inline annotations (`resolve_type`, intersections, `Partial`/`Pick`/`Omit`, closed-key sugar) and to the inferred type of an object literal without a spread. Three deliberate exceptions keep the old form:

- **Function parameter types** (`Type::open_param`): an anonymous parameter annotation is the STRUCTURAL parameter of D3a. It stays unsealed so a wider record is monomorphised per layout and shared, not copied (`monomorphize::is_anon_struct_param`; `test_d3a_*`).
- **A literal checked against `AnyVal`** (`Checker::dynamic_literal`, set by `check_expr` for an object/array literal against the dynamic top type, and for a record literal passed to an `AnyVal` parameter or to `fromJson`): wire-shaped data stays a string-keyed map, as D2 says ("dynamic objects inside `AnyVal`").
- **A literal with a spread** keeps the map form.

`Error` stays the unsealed structural alias.

**What a packed anonymous record exposed (all fixed here).**
- *Boxed record read as a map.* `AnyVal`/union boxes now hold `TAG_RECORD` for these records, so every consumer that unboxed to a `LinMap` forces one instead: `sumnode_project_from_boxed` (a sum projected from a boxed record), `Unbox` to an unsealed object (`is Error`, an open `{}`; the conversion table now says `Fresh` and the lowerer registers the `lin_to_map` result), the spread merge, the object rest, `lin_length_dyn`, and `lin_from_json` (decodes through the map view, so `3` still becomes `3.0`).
- *`if` join.* `join_branch_types` collapsed `{ a, b }` and `{ a }` to the structurally wider `{ a }`, narrowing by copy and dropping `b` for any later dynamic use (a bug on master for named records too). Two records of different layout now join as a union.
- *`R | Null` merge.* `if c then { .. } else null` over an inferred literal needs an explicit identity `Coerce` into the nullable-record carry class (and the escape analysis treats it as escaping), otherwise the phi resolved to `PackedStruct` and `is P` read the refcount word as a tag.
- *Runtime-key write.* `rec[k] = v` on a packed record crashed (`lin_object_set` read the struct as a map header); `lin_record_set_field` stores by name. A write to an ABSENT key is a no-op (a record cannot gain a field; it was an insert for an un-annotated literal before).
- *Equality* of two packed records compares by layout (`layout_eq`), not by `Type` equality (field order).
- *CSE.* A value stored into a fresh record/array literal escapes (`{ "f": orig }` then `w["f"]` is `orig`); `redundant_read` evicted nothing when the alias was written.
- *Generic inference.* `T[]` against an unsolved inference variable binds `T` to `AnyVal` (so `push(bA, { .. })` over an array held as `AnyVal` does not pin `T` to a packed layout and push into a copy).
- *Two leaks that exist on master for named records.* `set(arr, i, rec)` coerced its result to `Null` through the record-to-map materialisation and leaked the map (about 1 KB per call); the inline merge sort (`lower_sort`) never released its fresh element reads (about 130 B per sort). The `rc_exact` model for `FieldSet` / `IndexSet` over packed receivers (the store retains, it does not consume) and for `runs[i]` over `T[][]` (borrowed) was wrong and is corrected.

**Fixed field set (maintainer decision).** A packed record has a fixed set of fields, enforced by the checker (`infer_index_assign`): a write to a field the record does not have is a compile error, and so is a write through a runtime (non-literal) key; both messages suggest annotating the value `{ String: T }`, the dictionary type. The alternative (infer a literal as a map when its binding is later written with a runtime key) was not done: it needs a scope scan at every `val` and would make the representation depend on code after the binding. At run time nothing is dropped silently: `lin_record_set_field` (reached through a generic body specialised to a record) boxes the value by repr (a raw nullable record, `S | Null`, sum node, packed record by pointer so a same-layout record is aliased), faults when the field is absent, and faults when the value's tag does not match the row's kind.

**Same field set, different order (#320 review).** `Type` equality ignores field order, so two records over the same fields in a different order were treated as one layout: `coerce_is_carry` (identity Coerce between all-scalar records) now compares `layout_eq`, and the join of two records over the same field set is field-wise (a numeric field widens: `{ "x": Int32 }` / `{ "x": Float64 }` is `{ "x": Float64 }`) keeping the then-branch order, the other branch re-packed with the numeric conversion in the projection. Only a genuinely different field set keeps the union. Printing order is unchanged (it is layout order, so a literal prints in the order it was written).

**Review fixes (#320).** `fromJson` decodes a packed record at every level (`decode` converts a `TAG_RECORD` to its map view and returns the converted copy); CSE treats a value stored by `FieldSet`/`IndexSet`/`MakeObject`/`MakeArray` as escaped; the exact verifier's `IndexSet` model is non-consuming for any packed-record receiver.

**Second review (#320).** (1) The escape analysis and codegen share one gate, `Type::union_keep_packed_record_safe`: a record coerced into any union that passes it is boxed by pointer, so it escapes (it was stack-allocated when the union did not contain the record's own layout). (2) A named descriptor's dedup key includes the nested layout of a record/array row, so `{ "in": { "y", "x" } }` and `{ "in": { "x", "y" } }` no longer share one descriptor; the by-name projection of a nested record row projects (or aliases on a layout match) instead of copying the pointer, and the packer projects a nested `TAG_RECORD` of another layout. (3) The runtime-key / absent-key compile errors apply to every non-empty `Type::Object` (so also an open anonymous parameter, which specialises to a packed layout), except that a runtime key whose static type is a closed set of string literals (`type K = "a" | "b"`) is allowed when every member is a field, and an integer-literal key naming a field of a closed-integer-key record is its decimal-string field (`m[2] = ..`); a closed key set naming a sum-typed field is refused (a `*SumNode` is projected by generated code the runtime cannot reach). (4) CSE treats the source of any `Coerce` as escaped (a packed record boxed to `AnyVal`, or cast into `R | Null`, is the same struct). (5) `lin_record_set_field` accepts `Null` for a nullable record row and faults clearly for a sum-typed row; a runtime-key write into an `AnyVal`-held record dispatches on the tag (`TAG_RECORD` stores by name; it used to hand the struct to `lin_map_set`).

**Behaviour changes.** An un-annotated record has a fixed set of fields (see above); use a `{ String: T }` map for a dictionary. An un-annotated `if` over two differently shaped literals is a union, so `{ ...p, [k]: v }` over it infers the precise `{ String: A | B | C }` instead of `{ String: AnyVal }`.

## ADR-122: One record-slot classifier (`Codegen::field_slot`) (simplification stage 8, step 1)

**Context.** Four things each re-derived "what physical slot does a record field of this type occupy" with their own `match` over `Type`: the heap-descriptor kind (`sealed_field_kind`), the named-descriptor kind (`sealed_named_field_kind`), the slot size (`sealed_slot_size`, which re-asked the first one and then special-cased tagged and pure-IntLit-union fields), and a boolean `is_tagged_field`. Twenty-odd sites in codegen then combined those answers by hand (`is_tagged_field(t)` first, then `sealed_field_kind(t).is_some()`, then `== Some(KIND_SUMNODE_FIELD)`), so adding a slot class (a nullable pointer slot, a raw pointer element) meant finding every such combination. Both #314 and #320 had bugs where one site's combination missed a class.

**Decision.** `Codegen::field_slot(&Type) -> FieldSlot` is the only classifier: `Scalar`, `Ptr(Str | Array | Map | Sealed | SumNode)` or `Tagged`. The heap kind, named kind, size and alignment are methods on it (`FieldSlot::heap_kind`, `PtrSlot::named_kind`, `sealed_slot_size`); `sealed_field_kind` and `is_tagged_field` are deleted and every site asks `field_slot` (`is_heap()`, `== FieldSlot::Tagged`, `== FieldSlot::Ptr(PtrSlot::SumNode)`). A new slot class is a new enum variant, and every exhaustive `match` on it fails to compile until it is handled. Behaviour is unchanged: `ir_compare.py` reports 0 differences over all 82 benchmark builds (opt and no-opt), the benchmark snapshots are unchanged, and `slot_tests` pins the classification and size of every slot class.

**Stage 7 items that were examined and not done (and why).** (1) *Borrowed tagged reads.* The read of a union-typed tagged field already is a borrowed `TaggedVal*` (the slot's own address); the `CloneBox` the lowerer adds for an owning read is removed by the CloneBox-read elision (`rc_elide`) whenever every use of the value is a borrow (`??`, `== null`, `is`/`match`, comparison, interpolation, `toString`, a borrowed callee parameter). Probe programs over `String | Null`, `String | Int64` and `AnyVal` fields show no `lin_tagged_clone` except where the value is stored or returned, which genuinely needs its own reference. (2) *Nullability as a pointer attribute for `String | Null`, `T[] | Null`, `{K: V} | Null`* and (3) *raw pointer array/map elements* have no standalone win: a `String | Null` value is a boxed `TaggedVal*` everywhere outside the record, and a pointer slot has no `TaggedVal` to lend, so a read would have to allocate a box where today it lends the slot. They only pay once locals, parameters, returns and elements of that type are also raw nullable pointers, which is the per-type-class table the slot classifier is the first step towards (a `Ptr(..)` slot that may be null and a `Ptr` element storage are new `PtrSlot`/element-kind rows, not new code paths).

## ADR-123: One descriptor walk, one slot store, and the frozen migration twins deleted (simplification stage 8, steps 2 and 3)

**Runtime walkers.** Release, payload release, payload retain, freeze (struct and payload), transfer clone (struct, packed array, sum node) and the sum-node release/freeze each decoded the `{ u32 offset, u32 kind }` descriptor with their own loop and their own `if kind == KIND_TAGGED` followed by a `match kind { .. _ => {} }` over raw `u32` codes (seven copies). Now `sealed::for_each_slot(base, desc, rebase, f)` is the only decoder of a sealed descriptor and hands each walker a `Slot` (`Ptr(PtrKind, slot_addr)` or `Tagged(slot_addr)`); `sumnode::for_each_variant_slot` does the same for the variant-indexed sum descriptor with its own `VariantSlot` enum (the sum namespace has no Map/tagged kind and its `KIND_SUMNODE` shares `KIND_MAP`'s number, so the two cannot be confused). Every walker matches the enum exhaustively; the named-descriptor readers/packers (`NKIND_*`) match `NKind` exhaustively, with the unknown-code fallback kept as `None`. A new slot kind is a compile error in each walker. One behaviour change falls out: the 0xFE array-element transfer clone ignored `KIND_SUMNODE_FIELD` (`_ => p`, aliasing the node across threads); it now clones it like every other walker.

**Codegen store.** Literal construction (`sealed_construct`) and field writes (`compile_ir_field_set`) each had their own copy of "put a value into a slot" with slightly different rules. They are one function now, `Codegen::store_field_slot(slot_ptr, field_ty, val, val_ty, SlotStore { owned, replace_old, raw_nullable_record })`. Two real bugs on master disappeared with the duplication: (1) a write whose value aliased the old value (`r["name"] = r["name"]`, also for `xs`, `opt`, `pt`) released the old pointer BEFORE retaining the new one, so the value could be freed in between (a use-after-free; the adversarial program printed garbage and then hung on master); the store now retains first. (2) a field write skipped the "union unbox borrows from the source box" retain that construction had, and the anonymous-object-slot map normalisation that construction applied to a boxed record. IR differences against master are instruction order only (retain before store) plus value names.

**Deleted.** `lower/conv_legacy.rs` and its six `drift_check` call sites, `lin_ir::classify_drift` and `LIN_CLASSIFY_DRIFT` (and its CI env), after both gates reported zero disagreements across stdlib, examples, benchmarks, RAPTOR and the integration suite for the whole of stages 1 to 7. `LIN_CONV_DRIFT` stays: it is the live check that codegen performs no conversion the table does not name, and it cross-checks the table's ownership against the lowerer's registrations. `LIN_CONV_TRACE` still prints the per-query matrix.

**Not done in this step.** `Index`/`Push`/the packer and projector loops (`sealed_project_from_hint`, `sealed_materialize_to_map`, the array-element readers in `index.rs`) still carry their own per-slot cases; they read through `field_slot` (ADR-122) but do not yet share one load/convert function. Nullable pointer slots and raw pointer elements remain as ADR-122 describes.

## ADR-124: One projection load (`Codegen::load_projected_field`) (simplification stage 8, step 3)

**Context.** `store_field_slot` (ADR-123) made the store side one function. The read side of a record projection (a packed source into a record of another layout, a boxed record into a packed one, a `LinMap*` / boxed object into a packed one) still had three copies of the per-slot-class read-and-ownership ladder: the known-packed-source loop, the `TAG_RECORD` by-name fallback inside `sealed_project_from_hint`, and two byte-identical map-source loops (`emit_sealed_proj_loop` and the non-union branch), plus a dead `use_offset_path = false && ..` branch.

**Decision.** `FieldSource { Offsets, ByName, Map }` names where a projection reads from and `load_projected_field(src, key, target_ty, shells) -> (value, store_ty, owned)` is the only place that picks the read (const-offset load, `lin_record_read_i64` / `_ptr_retain` / `_get_field`, `map_get` + unbox) and its ownership for each target slot class; `project_fields` loops it and builds the struct through `sealed_construct` (so the store is `store_field_slot`). The by-name ladder is a `match` on `field_slot`, exhaustive over `Scalar | Tagged | Ptr(..)`. The three loops and the dead branch are deleted. LLVM IR is identical to master on all 82 benchmark builds.

**Not done (and why).** *Nullable pointer slots* for `String | Null` / `T[] | Null` / map and *raw pointer array/map elements* are not added: ADR-122's analysis stands (a `T | Null` is a boxed `TaggedVal*` outside the record, so a pointer slot would make every typed read allocate a box where today it lends the slot's own address), so there is no A/B win to be had until locals, parameters and returns of those types are raw nullable pointers as well. They remain rows to add to `field_slot` / `classify` together with that ABI change. The array element readers in `index.rs` and `lin_array_get_tagged` still dispatch on the runtime `elem_tag`; a shared element load needs the raw-pointer element storage and was left with it.

**Found.** #326: a record with an int-literal-union or sum-typed field is not array-packable, so `rows[i]["f"] = v` writes to a copy (identical on the previous base).
## ADR-125: Records with int-literal-union or sum-typed fields are array-packable; a write through an array element is never dropped (#326)

**Context.** `Type::is_sealed_array_field_packable` rejected an integer-literal-union field (`1 | 2 | 3`, a 4-byte `NKIND_INT32` slot) and a sum-typed field (an 8-byte `*SumNode` pointer slot, `KIND_SUMNODE_FIELD`), although `field_slot` classifies both and every descriptor walk (release, retain, freeze, transfer, boxed read) handles them. `R[]` for such a record was therefore a boxed `Object[]` of maps, `rows[i]` PROJECTED a fresh struct, and `rows[i]["f"] = v` wrote to that copy: the write was silently lost (#326). The same boxed arrays also read a nullable-record field as `{}` and lost `rows[i]["pt"]["x"] = v` (the nested record was a copy too).

**Decision.** (1) Both field kinds are packable, so such an array is the pointer-backed 0xFD array: an element read is the shared struct, a field write reaches it, `acc[0]` aliases `bs[0]` like every other packed record array. (2) For an array that STAYS boxed (a record that is still not packable, e.g. mutually recursive records), the lowerer no longer projects the element for a field write: `rows[i]["f"] = v` reads the element's shared `LinMap` (an owned +1 unsealed object) and sets the field on it generically (`boxed_array_elem_write` in `lower/expr.rs`), so the write reaches the array.

**Runtime packing of a sum field (#329 review).** Admitting sum fields to 0xFD packing made every dynamic sink that packs a record from a boxed source reach `pack_named_payload_impl`'s `NKIND_SUMNODE` arm, which faulted. The named descriptor's nested slot for a sum row now carries the sum's PROJECTOR (`LinMap* -> *SumNode`, +1; `get_or_build_sumnode_projector`), and the packer retains a `TAG_SUMNODE` source, projects a `TAG_MAP` / `TAG_RECORD` source through it (via `lin_union_force_to_map`) and clears the slot on Null. `named_desc_same` compares a sum row's nested slot by pointer and never walks it as a descriptor, and the descriptor cache key hashes a sum field's type. Same-layout `TAG_RECORD` sources keep their alias path (`named_desc_same` -> retain the pointer); a different layout is rebuilt through a map. A nested sum (`Outer { inner: Inner { s: Shape } }`) works because the nested descriptor is built the same way.

**Boxed arrays.** An array that stays boxed (a record that is still not packable) receives `rows[i]["f"] = v` and the nested `rows[i]["pt"]["x"] = v` on the element itself: the key and the value are lowered first, then the element chain is read as an owned `AnyVal` box that shares the element (a tagged-array get, then a dynamic string-key get per nested step), and the write is the dynamic set, which dispatches on the element's tag (`TAG_MAP` writes the map, `TAG_RECORD` writes the struct by name). This replaces the first version's unsealed-object read, which assumed `TAG_MAP`.

**Fixed (#330).** Reading a field of a boxed-array element crashed for a nullable-record field (`xs[2]["b"]`) and returned Null/0 for an element stored as `TAG_RECORD`. The fused `BoxedArrayFieldGet` (a borrowed interior read) now fires only for scalar / String / Array / FixedArray / Map / Function / unsealed-Object fields, has a `TAG_RECORD` arm (`lin_record_read_i64` for scalars, `lin_record_get_field` + unbox + drop the box otherwise), and reads a Null element, missing field or foreign-shaped element as 0 / false / null without unboxing a NULL box; a nullable-record, sum, nested-record or boxed field takes the generic element path, which projects it correctly. Making mutually recursive records packable was not attempted (larger than the read fix).

**Evidence.** `benchmarks/micro_sum_field_array.lin` (1000 records, 3M element updates): 0.22 s on master (the element writes were lost, so it also printed the wrong total) vs 0.01 s now with the right total. IR is identical on every other benchmark; the full suite passes unchanged.

## ADR-126: An ownership insertion pass derives retains and releases from instruction facts (simplification stage 9, step 1)

**Context.** Every `Retain`/`Release` was placed by hand in `lower/` (`register_owned`, `own_for_read`, scope-exit releases, keep sets, `escape_alias`, per-site special cases): about 200 registration sites. The recurring bug class was a hand-placed decision that disagreed with what codegen or the conversion table does. ADR-116's exact verifier made those disagreements visible but did not remove them.

**Decision.** `lin_ir::rc_insert` (run after `repr::run`, before `rc_elide`) derives the RC of a value from two facts per instruction: what each *definition* gives the function (`Owned` +1, `View(parent)`, `Stable`, `RetainAtDef`, `Phi`, `Immortal`) and what each *use* does to its operand (`Borrow` or `Consume`). The tables mirror codegen and `rc_exact` instruction by instruction. The placement rule is Perceus: an owning alias class (Copy/Bind/identity-Coerce share one count) holds a token exactly while it is live; a consume that is not the last use takes a new reference first; the last use moves the token; a borrow-only last use is followed by a release; a class that dies on one arm of a branch is released on that edge (the edge is split when the target has other predecessors). A view stays valid because every use of the view is also a use of its parent; a view that is live across an instruction that may mutate or free (a call, a store) pins its own reference at the read instead.

A class is *taken* only when every def and use of every member is in the tables; anything else (boxes and unboxes, `CloneBox`, `*IfDistinct`, cells, immutable-global stores, tail calls, conversions that alias a payload) leaves the class to the lowerer. The pass strips the lowerer's `Retain`/`Release` of taken classes and re-derives them. Migration is therefore by shrinking the Unknown set and then deleting the lowerer paths that only fed taken classes. `LIN_RC_INSERT=1` enables it; `LIN_RC_INSERT_STATS=1` reports how many classes were taken and why the others were not; `LIN_RC_INSERT_{ONLY,SKIP,CLASSES,DUMP}` bisect a miscompile to a function and a class (all knobs are read once).

**Facts the hand placement had hidden** (each found by running the pass over the corpus):
1. `GlobalValSet{immutable:true}` is a plain store that takes no reference; the producer's +1 must outlive the whole run, which only the lowerer's scope end knows. Such values are not taken.
2. A borrowed read out of a container whose result is not a managed class (a boxed-union `Index` result that is `CloneBox`ed next) needs the container alive; the container class is not taken.
3. `rc_elide` assumed a `Release` of some other value cannot free the value a Retain/Release pair protects. Hand placement always released parents after children, so it held by accident; with insertion a parent is released at its last use. `instr_is_interference` now treats any other release as interference.
4. A function with a self `TailCall` consumes its parameter slots in codegen's back edge; its classes are not taken yet.

**Consequences.** One place decides retain/release for taken classes, and the placement is by liveness (earlier frees, no pair around a borrow). The exact verifier and the pass share one model of instruction effects, but are independent implementations; the corpus gate runs the verifier over the pass's output. Default is off until the A/B gate is clean.

**Addendum (stage 9b, soundness fixes from the #332 review).** (1) `clobbers` now treats every intrinsic with an argument that can hold code (a function, stream, iterator, handle, or any boxed `AnyVal`/union/generic value) as a clobber, even when all its parameters are `Borrow` (`StreamFor`/`Find`/`Some`/`Every`/`While`, `SharedWithLock`, `Retry`, `Serve`, stream `Map`/`Drain`/`Collect`, ...): a closure can write through any alias, so a view live across one pins its own reference. (2) Edge splitting for taken phi operands now decides by terminator kind (anything but `Jump`), not by the number of distinct successors: a `CondJump`/`Switch` whose arms share one target dedups to one successor but does not carry its phi operands as a consume. (3) The argument of an intrinsic whose result is neither managed nor a plain scalar is never taken, whatever the ret convention (the `Box*` family returns `Own` without a bump); `ObjectRest`'s source is not taken. Each has a unit test in `rc_insert_tests.rs`; (1) also has an end-to-end test under ASan.

**Addendum (stage 9b-2): conversion classes.** Facts from `conv::convert`, no new instruction variants. (1) An `Unbox` into a managed value is an owned +1 when the table says `Fresh` (the box is only read) and a value pinned with the pass's own reference at the read when it says `Borrowed` (an alias of the box's payload; valid however the lowerer then frees the box), except when that box's shell is freed alone (`FreeBoxShell*` on it), which hands the payload's reference to the alias and is not modelled. The fresh projections (`AnonObjectProject`, `SealedRecordReproject`, `FlatArrayRestride`, `NestedArrayReproject`) are an owned result of a borrowed source. (2) A `Box` of a string / array / map takes no reference (`lin_box_str` and friends alias the payload; only `lin_box_record` retains): when every use of the box is a borrow (a non-partial call to a Lin function, a binary operator, the lowerer's `FreeBoxShell*`), the box is an unmanaged temp whose uses are also borrows of its payload, so the payload is released after the shell is freed and never before. A box that is returned, stored, phi'd or handed to a runtime symbol (whose result may alias its argument) keeps its payload with the lowerer, as does `Box` of a record. This replaces nothing in the lowerer yet: `FreeBoxShell` and `FreeBoxShellIfDistinct` stay, because the shell is not a reference count; what the pass no longer needs is the lowerer's `move_style_box` guess about who owns the payload. (3) `LinFunction::rc_inserted` marks a function whose RC the pass placed; `rc_elide`'s extra interference rules (any other release, any field write) apply only there. Applying them to hand-placed functions cost a 7x slowdown on `nbody` (it kept the retain/release pairs of module-level array reads in a tail-recursive loop) and added runtime calls to 11 IR snapshots; with the gate the flag-off IR is byte-identical to master. (4) Review of #333: `can_hold_code` is recursive over array elements, record fields, map values, union arms and tuples, so a closure inside a container argument is a clobber.

**Addendum (stage 9b-3): tail calls, union reads, review fixes.**
(1) *Tail calls.* A self `TailCall` is a back edge into the parameter slots (codegen: the entry values are borrowed; every argument is stored into its slot, which then owns it; the slot's old loop-owned value is released unless a new argument aliases it, and an argument listed in `fresh` is exempt from that guard). So a tail argument is a consume, except an argument that is its own parameter passed through (the slot keeps what it has), and every consumed argument carries its own +1 and is marked `fresh`, so the old value is always dropped. Functions with a function-typed parameter (owned by the callee, not modelled by the back edge) are still left to the lowerer.
(2) *Borrowed union reads.* An `Index`/`FieldGet` whose result is an unmanaged pointer into a managed container (a boxed union element) used to make the container not-taken. When every use is an instantaneous read (clone, retain/release, comparison, a borrowing call or intrinsic, a copy into a container, an unbox) and it never escapes (return, phi, capture, cell or global store), the container only has to stay alive until the read's last use: every use of the read, and of a `CloneBox` of it (which `rc_elide` may elide into the read), is a borrow of the container. `LinFunction::read_parent` records the pairs so `rc_elide` can tell which writes can invalidate such a read: a clone of a mutable module slot's value only a store to that slot, a read out of a container only a write that may target it (equal static type, or either side unresolved). The first version made every release and write an interference for the clone elision; that kept a `lin_tagged_clone` per step in `dijkstra` (+9%) and is why the rule is precise.
(3) *Review of #334.* The table says `Borrowed` for any `M | X -> M`, codegen does a bare `unbox_ptr` only for exactly `M | Null` (anything else goes through `lin_to_map`, +1), so `conv_def` follows codegen for map targets: with the pass's pin on top, the table's answer leaked a map per evaluation. `Instruction::Unbox` is codegen's bare `unbox_ptr` whatever the table says, so it is not modelled. "Shell freed on its own" is decided on the union-find root of the box, not the exact temp. The end-to-end repro test removes `LIN_RUNTIME_LIB` (which `lin_cmd()` points at the mimalloc runtime and `lin build` prefers) so ASan really links the ASan runtime, and keeps the original captured-`var` (cell) case as a second case.


**Addendum (stage 9b-3b): review of #335.**
(1) *Exact tail-call slots.* A slot whose parameter class is taken is listed in `LinFunction::tco_exact_slots`, and codegen's back edge follows the pass's protocol for it instead of its alias-guard heuristics: an argument that is the slot's own parameter temp (the pass rewrites a pass-through argument to exactly that temp) is untouched and does not set the loop-owns flag; a `fresh` argument carries its own +1, so the slot's previous loop-owned value is released unconditionally and the slot becomes loop-owned; any other argument (an immortal literal) releases the old value and leaves the slot borrowed. At loop exit a loop-owned exact slot is released with no entry-pointer guard (a swapped-in parameter legitimately equals an entry pointer and used to leak). The parameter class and the class of every argument it receives are taken together or not at all ("tail-call slot coupling"), so a slot is never half exact. `fresh` is rebuilt for exact slots (pass-through indices dropped), not only added to. This also fixes a use-after-free the old protocol had when a passed-through entry value was replaced later (`tco_owns` was set on every back edge). (2) *Union reads.* A union element read is only a container-lifetime instant when its `Unbox` is a scalar copy or a conversion the table models (an owned +1 or the pass's own pin), and a borrowing intrinsic only when its result is a value, a managed class or an owned result; a bare `Instruction::Unbox` of a managed payload or an alias-returning borrow keeps the container with the lowerer. (3) `rc_elide`'s write interference for an elided clone compares alias roots as well as static types (an identity `Coerce` / `Bind` can change the static type of the object written through). (4) `conv::map_narrowing_is_bare_unbox` is the one predicate for "this `M | Null -> M` is a bare `unbox_ptr`", used by codegen and the pass. (5) *Default build: reads of a mutable variable.* The borrowed value of a mutable module slot (`GlobalValGet{immutable:false}`) or a captured `var` cell (`CellGet`), and every alias of it (`Copy` / `Bind` / identity `Coerce`, resolved through the alias roots), is only valid until something assigns the variable. `rc_elide` therefore treats an instruction that may assign it as interference for both the `CloneBox` elision and the `Retain`/`Release` pair elision (a plain refcounted global or cell too; the owning read's reference is what keeps the old value alive). "May assign" is decided by a module-wide `Writes` summary: the functions that contain a `GlobalValSet` of the slot (any `CellSet` for cells), closed over direct calls (a `Named` call that resolves to a function of this module counts as direct). It is deliberately simple and has limits. (a) Closures: a closure that assigns the variable can run through an indirect call or a call handed a value that `can_hold_code`, and only exists when some `MakeClosure` / `MakeNamedClosure` targets a function that may assign it; the summary then also treats every function that makes such an opaque call as a writer. (b) Imports: once such a closure exists, an import may have stored it (`lib.on(f)`, later `lib.fire()` with no code argument), so every unresolved `Named` call other than a runtime `lin_*` symbol is a write; a runtime symbol is one only when it is handed code. (c) A slot this module never assigns may be an imported `export var`, which any imported function can assign: every call is a write for it (a pure intrinsic, by `rc_insert::clobbers`, is not). (d) Cells are not tracked per cell: any `CellSet` writer function counts for every cell. (e) It does not model threads (`async` thunks cannot capture `var`s, ADR-022) or writes through a container the variable points into (those are the container-read rules). Where the summary cannot tell, the answer is "may write", so the cost of a limit is a kept `lin_tagged_clone` or a retain/release pair, never a use-after-free. The IR delta is none on the benchmark corpus. (6) *Modelled unbox of a union read.* A union read accepted as an instant use because its unbox is modelled keeps its container only when the unbox's result class is taken after all; otherwise the container is left to the lowerer too.

**Addendum (stage 9b-4a): the box lifecycle, measured.** A union box (`TaggedVal` shell) is in one of three states: an ALIAS of its payload (`lin_box_str` / `lin_box_array` / `lin_box_map` take no reference; freeing it frees only the shell), an OWNER of it (a fresh call result, `lin_box_record`, a `CloneBox`; a full release frees payload and shell), or MOVED (the payload's reference went to a container; only the shell is left). `LIN_BOX_AUDIT=1` (with `LIN_RC_INSERT=1`) prints, per `Coerce` box, its kind and the categories of its uses. Over calc + dijkstra + interp (431 boxes): 207 alias + 21 alias-to-runtime-symbol + 18 scalar/owner boxes are TRANSIENT argument boxes (a borrowing call, then `FreeBoxShellIfDistinct` against the call result: 59%); 84 scalar and 12 alias boxes are returned; 28 are phi operands; 9 are read and shelled; a handful end in a full `Release`. The `IfDistinct` exists because a callee may return its borrowed union parameter, handing back the very same shell: it is a property of the callee's return convention, not of the box. Decisions: (1) explicit new box instructions are NOT added: the conversion table already names the state at the definition (`Coerce` + `ConvKind::Box` + the payload type), and the lowerer's `FreeBoxShell*` / `Release` choice is the end of life; new variants would have to be carried through every pass for no extra information. (2) The pass models the OWNER state of an alias box without tracking the box as a class: a box of a string / array / map that is not a transient borrow (`box_parent`) and whose shell is never freed on its own is an owner, so the `Coerce` CONSUMES its payload (the pass supplies the reference `lin_box_str` does not take); the lowerer's full release of the box then balances it. This takes the payload classes of returned, phi'd and stored boxes. (3) What remains for a later stage is making union values themselves classes (the pass does not manage `TaggedVal*` temps at all today: only plain refcounted types are classes), the "every return is owned" convention for a callee that returns a borrowed union parameter (the precondition for deleting `*IfDistinct`), and the tail-call functions with function-typed parameters.


**Addendum (stage 9b-4b): callee-owned returns, positive box ownership.** (1) *Review of #339.* An alias box is an OWNER only by a positive check (`rc_insert::owner_boxes`) over its flow group (the box, every `Copy` / `Bind` / identity-`Coerce` alias, every phi it feeds or is fed by): something in the group reaches a full `Release`, a `Return` or a container / cell / global / closure store, nothing in it is ever the freed value or the `other` operand of `FreeBoxShell*` / `ReleaseIfDistinct` / `ReleaseRawIfDistinct`, no member is handed to a call whose result group is shell-freed (the callee may hand the same shell back and the free would take our box with it), and it is not handed to a tail call. A read-only box with no ending, a phi whose result is shelled, and an identity-returning callee's argument box therefore stay with the lowerer. The audit also records tail-call and branch operands. (2) *Callee-owned returns, made checkable.* Lin functions already return an OWNED union: a returned union parameter is `CloneBox`ed, never handed back as the caller's shell. `lin_ir::box_shell` proves it per function (a `Return` operand may be a parameter, an alias of one, a phi of one, or the result of a call that may hand an argument back; to a fixpoint over the module's direct calls, with the exported facts of already-compiled imports) and rewrites the lowerer's `FreeBoxShellIfDistinct { val: shell, other: result }` into `FreeBoxShell { val }` when the result is that of a call to a function that provably does not return an alias; an unresolved callee (an import not yet compiled, an indirect call, a runtime symbol) keeps the guard. The IR delta is a rename (`lin_tagged_free_box_if_distinct` -> `lin_tagged_free_box`, one call site each, counts unchanged in all 42 snapshots) that removes the pointer comparison.


**Addendum (stage 9b-4c): which guarded shell frees remain.** `box_shell` also resolves a guard when the call's result type cannot be a `TaggedVal` shell at all (a string, array, record or scalar result is never the caller's argument shell), and for runtime symbols audited against their definitions to return a fresh value on every path (`RUNTIME_FRESH_RESULT`: `lin_array_slice_dyn`, `lin_array_concat_dyn`, `lin_array_append_dyn`, `lin_array_prepend_dyn`, `lin_array_unique`, `lin_stream_cycle`, `lin_keys_any`; each ends in `alloc_tagged` / a new array / a new stream). `LIN_BOX_SHELL_REPORT=1` lists the guards that stay. Over calc + dijkstra + interp + knucleotide the only call-result guards left are indirect calls (the callee is any closure of any module, so the answer needs a whole-program invariant that the compiler does not enforce). Not every `FreeBoxShellIfDistinct` guards a call result: the combinator lowering uses it with `other` an element, an accumulator or a reduce result (`combinator.rs`), which is a different aliasing question, so the instruction is not deleted yet.


**Addendum (stage 9c): `micro_map_rmw`.** The +11-13% with the flag on had two causes, both in how the pass treated a hot loop over a module-level `var m` (`val cur = m[k]; match cur ... m[k] = cur + 1`). (1) A read of a MUTABLE module slot was `RetainAtDef`: one retain and one release of the map per access. It is now `Def::Root`: the read takes its own reference only when its live range crosses an instruction that may assign THAT slot (the module-wide `Writes` summary of ADR-126 9b-3b, computed once per module in `rc_insert::run`), so a read that is just indexed or stored through (`IndexSet` writes into the map; it does not assign the slot) needs none. A class that is consumed (returned, stored) still retains first, as for any borrowed class. (2) The `CloneBox` of the map-element read was kept because the `IndexSet` that follows the last read counted as invalidating the borrowed element, and because the clone's own `Release` in the join block counted as a use that kept it live around the loop back edge. The invalidation window now ends at the last REAL read of the clone: the clone's `Release` is not a read, and liveness stops at the defining block (a read in the next iteration is of a new clone). Release build, min of 7, ms (master flag off / master flag on / this PR flag off / flag on): `micro_map_rmw` 381 / 434 / 382 / 356; `knucleotide` 108 / 118 / 108 / 106. The window change also applies to the default path (it is sound there for the same reason): `ir_compare` shows two fewer `lin_tagged_clone` / `lin_tagged_release` pairs in stdlib code, nothing in the benchmark snapshots.


**Addendum (stage 9d): boxed unions as classes.** A union value (`TaggedVal*`: a union, `AnyVal`, a generic) is two tokens: the 16-byte SHELL and the PAYLOAD reference. The pass now takes these values as classes of their own, with the box lifecycle that 9b-4 measured (`LIN_BOX_AUDIT=1` prints `UNION <def> | <uses>` per temp).
(1) *Definitions.* `Owned` (shell and payload: a call result, an indirect call result, `CloneBox`, a scalar box, a sealed-record box, an array `Index` read, a phi); `AliasBox` (shell only: `lin_box_str` / `_array` / `_map` / `_function` and the unsealed-object box take no reference, so the box is the payload class's alias and every use of it is also a borrow of the payload class, which therefore outlives it; box and payload classes are taken together or not at all); `Stable` (a parameter, a capture, an immutable global: nothing held). A runtime-symbol call result is owned only when the symbol is audited to return a fresh value or takes no union argument; an intrinsic result only for an allocating intrinsic (`BoxStr` / `BoxArray` / `BoxObject` / `BoxFunction` are alias boxes, not owners).
(2) *Uses.* `Borrow` (calls, comparisons, tests, `CloneBox` source, a record / map literal field, `Push`, the audited runtime symbols `lin_iterable_length` / `lin_array_{concat,append,prepend}_dyn`); `ConsumeP` (an array element store takes the PAYLOAD reference and leaves the shell: a non-last or non-owning use retains the box, the owner's last use moves the payload and the pass frees the shell); whole-box consumers (`Return`, a phi edge, a cell init / set, a closure capture with a release kind, a mutable global): the last use of an owning class moves, the last use of an alias box first `Retain`s the BOX (a tagged retain takes the payload reference it lacks), and every other consumer gets a `CloneBox` of its own and the operand is redirected to it. The end of a class's life is a `Release` (owner) or a `FreeBoxShell` (alias box, or an owner whose payload moved into a store). Anything else (a field store, a runtime symbol not audited, an owning intrinsic, `Unbox`, a borrowed union view that would need a pinning clone, tail-call functions, cells' contents) leaves the class with the lowerer, as before. Cell pointers (typed like their contents) are not classes.
(3) *Indirect calls: a checked fact, not an assumption.* The lowerer `CloneBox`es a returned union PARAMETER, but a call that forwards its union argument (a runtime symbol or intrinsic that is not known to allocate) can still hand the caller's shell back, so "every Lin function returns an owned union" is a property to check, not to assume. `box_shell::ret_may_alias_param` decides it per function (only parameters that can be a caller's `TaggedVal` shell are seeded: a string, an array or a packed sum / record parameter cannot be; `lin_stream_repeat` allocates; `Freeze` allocates only for a boxed union / `AnyVal` argument in a boxed representation, where codegen freezes in place and returns a CLONE of the box (#281), and returns the SAME pointer for a sum node, a nullable record, a packed record and any concrete value, so those make the function a possible aliaser; `rc_insert` leaves a `Freeze` result with the lowerer in every case) and exports it as `LinFunction::ret_may_alias`. A DIRECT callee is judged by its own fact. An INDIRECT call can reach any Lin function of the program, so its result is fresh only when NO function of this module and of its imports may alias (`ANY_ALIAS_KEY` in the exported facts); otherwise the guard stays. Where resolved, `FreeBoxShellIfDistinct` / `ReleaseIfDistinct` become plain `FreeBoxShell` / `Release` (a release whose box type is unknown keeps its guard). The pass uses the same facts: a call result is `Owned` only for a callee (direct, named, indirect) that cannot alias, for an audited runtime symbol (`RUNTIME_FRESH_RESULT`) or one whose every argument is a scalar or a string (nothing to derive its result from); anything else is `Unknown` and leaves the class, and every box passed to it, to the lowerer's guards. Making every function's return unconditionally fresh was considered (always `CloneBox` a return that is not provably fresh); it needs a runtime-guarded release of the original (the original may or may not be the caller's shell), which is the machinery being deleted, and no Lin function in the corpus needs it. The default-path delta vs master is exactly the guard rename where it is resolved (`lin_tagged_release_if_distinct` -> `lin_tagged_release`, `lin_tagged_free_box_if_distinct` -> `lin_tagged_free_box`). What remains guarded: `ReleaseRawIfDistinct` (heap accumulators, where an identity reducer legitimately returns the same pointer), the combinator cases whose `other` operand is not a call result, and any call that may alias.
(4) *Verification.* `LinFunction::alias_boxes` (box -> payload) tells the exact verifier which boxes hold the shell only; a `Retain` of such a box takes the payload reference. A pre-existing default-path leak found while writing the tests: a self tail call that passes an alias box (`f(a, "t${n}", n - 1)` with a union parameter) leaks the shell; the pass leaves union classes in tail-call functions to the lowerer, so flag on and off behave the same there.
Coverage (`LIN_RC_INSERT_STATS=1` over benchmarks (incl. `benchmarks/compare`) + example mains, classes = plain heap values + boxed unions): 32719 classes, 91.0% taken, of which unions 15944, 89.9% taken, plain 16775, 92.1%.

**Addendum (stage 9e): union tail calls, union cells, more audited runtime symbols.**
(1) *Union classes in self-tail-calling functions.* A tail argument is a CONSUME of the whole box, exactly like a plain class: the slot's loop-back releases its old value with a full tagged release, so the slot must own a whole, independent box. The last use of an owning class moves, the last use of an alias box first `Retain`s the BOX (a tagged retain takes the payload reference it lacks), and every other consumer, including a parameter handed to a DIFFERENT slot (a swap), gets a `CloneBox` and the argument is redirected to the clone (`rewrites` handles `TailCall` arguments, skipping pass-through parameters; clones are marked `fresh`). A parameter passed to its own slot is untouched. Union parameter slots are `tco_exact_slots` like plain ones. This fixes, with the flag on, a leak on the default path that predates the pass (an alias box of a fresh string passed to a union parameter: the lowerer retained the box and never released the string) and a hang when the SAME alias box fills two slots (the loop-back freed it twice). The two tail-call arms of the old "boxed union in a tail-call function" bail-out are gone.
(2) *Union cell reads.* `CellGet` of a union cell is `Def::Stable`: a borrowed view of the cell's own box, valid until the cell is assigned or freed. Nothing is held for it, a consume of it takes its own box (a clone), and the lowerer already clones a read that outlives the next `CellSet` (the clone is its own class). Cell pointers (typed like their contents) were already excluded from the classes.
(3) *Runtime symbols audited as borrowing their union operands*, each read against its definition in `lin-runtime`: `lin_array_slice_dyn`, `lin_array_unique`, `lin_keys_any` (read the operand, build a new value), `lin_map_get_or_insert_array` (reads the map and key; a stored entry is retained by `lin_map_set`), `lin_stream_cycle` / `lin_stream_repeat` (take their own reference with `lin_tagged_clone`); all but the last two already returned fresh results.
Coverage (same corpus as 9d): 32719 classes, 93.3% taken; unions 15944, 93.4%; plain 16775, 93.3%. Left: functions with function-typed parameters that tail-call (649 classes, the back edge does not model callee-owned parameters), conversions (422), phi links, borrowed unions views read out of containers (`Index` / `FieldGet`), unaudited intrinsics (`Await`, `Async`, `Shared*`, `Request`, `Timeout`).

**Addendum (stage 9f): the insertion pass is the default.** `LIN_RC_INSERT` now defaults to ON; `LIN_RC_INSERT=0` selects the legacy hand-placed path, which is kept for now (nothing in the lowerer is deleted by this change; deleting the dead paths is the next step). The test harnesses that meant "the default path" (`run_asan_case(insert: false)`, the adversarial suite's `default_rc` module, boundary-fuzz oracle 7) now pin `LIN_RC_INSERT=0`; CI runs the corpus under both settings. Measured against master (release builds, interleaved, min of 7, 42 benchmarks): no regression beyond noise; the wins are `cse_field_reads` 30 -> 12 ms, `parallel_speedup` 34 -> 25, `cmp_interp` 63 -> 52, `cmp_parallel` 273 -> 237, `worker_roundtrip` 165 -> 143, `micro_array_push_index` 204 -> 186, `map_index_signature` 29 -> 24, `micro_sum_field_array` 9 -> 6; the rows that read as slower in the first sweep (`object_equality` 6/13, `cmp_knucleotide`, `cmp_pipeline`, `shared_lock`) are within +-2 ms over 25 interleaved runs (6/7, 93/94, 20/20, 25/27). IR snapshots (banked), against master: 68 call-site rises and 315 drops over 42 benchmarks (135 `lin_string_release`, 90 `lin_array_release`, 56 `lin_tagged_free_box`, 11 closure, 10 sealed, 9 map). The rises are (1) 58 `lin_tagged_release`, almost all of them the exchange for the 56 dropped `lin_tagged_free_box`: a boxed union that was a shell-only free of a clone, mostly the `print(toString(..))` box in each `main`, is now an owner released in full; (2) 6 `lin_array_release`, which are leaks the hand placement had (`genFwd` / `genSkip` in dijkstra, `parallel` main, `shared_lock`'s worker closure): the leak-count runtime shows identical live allocations at exit in both modes for every one of them (8 benchmarks checked, `compare/records` 5 -> 1); (3) `record_nullable_fields` main: `lin_tagged_retain` 0 -> 2 and `lin_sealed_drop_at_zero` 6 -> 7: the setup loop that builds the `Row` records (a boxed `Str | Null` / `Str[] | Null` phi operand takes the retain a whole-box consume needs; the hot read loop is unchanged). A `micro_match_nullable/score` rise (a retain/release pair around the second `p["y"]` of a narrowed `P | Null` parameter) was real and is fixed: `rc_elide`'s strict view rule ("any other release is interference") now applies only to releases of temps the pass took (`LinFunction::rc_taken`), so an untaken class's hand-placed scope-exit release no longer blocks eliding another pair in the same function; `score` now has fewer drop calls than master. `LIN_RC_INSERT` is read as opt-out only for `"0"`.

**Addendum (stage 9g): the opt-out is gone.** `LIN_RC_INSERT` is no longer read; the insertion pass always runs (`rc_insert::enabled()` is deleted, and so are the two-mode harnesses: `run_asan_case`/`run_asan_case_lib` lost their `insert` parameter and always build with `LIN_VERIFY_RC=exact`, the adversarial suite runs each program once, the fuzzer's oracle 7 and the legacy CI step are removed). The lowerer's hand-placed `Retain`/`Release` are NOT deleted by this step: the pass still strips them for the classes it takes and leaves them for the rest, so they remain the only RC for the untaken classes (about 11% of classes over the benchmarks, examples and the stdlib modules they import; reasons in `LIN_RC_INSERT_STATS=1`).

**Addendum (stage 9h): function-typed parameters are borrowed (decision 6, consumed).** Every function-typed parameter of a Lin function is now a BORROW, uniformly: the caller no longer retains a closure argument (`retain_call_arg` is deleted) and the callee no longer releases it at exit (the lowerer's param scope is deleted; `Class::param_owned` is gone). A callee that keeps a callback (stores it, returns it, hands it to an `Own` intrinsic such as `lin_async_spawn`) retains it itself, which the pass does for any consume of a class the function does not own; a fresh closure literal passed as an argument is simply an owned temp that the pass releases after the call. A uniform convention needs no per-function signature (module signature cache, indirect calls, boxed-ABI wrappers all keep working), which is why this replaces the per-parameter `param_conv` inference the ADR-115 note anticipated (the analysis in `param_conv.rs` is now unused). Runtime symbols (`lin_*` called by name) keep their per-symbol conventions and are not judged. Effect on the pass: the "tail-call function with function parameters" exclusion (649 classes over the corpus) is gone, since a function-typed parameter is an ordinary borrowed exact slot; the exact model starts every parameter as a view and treats a function argument of a Lin call as a borrow. IR snapshots: five `lin_closure_release` rises in `main`/`roundTrip`/`hammer` (the caller now releases the closure it built; the matching release left the callee: `async`, `poolAsync`, `withLock` lose one each), no other change. A partial application (`f(x,)`) is a closure that outlives the call, so it now OWNS what it was given (review of #399: a closure argument used to be kept alive only by the caller's retain, and the other argument types were never retained at all): `own_partial_arg` takes a reference per supplied argument (a `lin_tagged_clone` for a union or, on the boxed closure-value path, for each boxed argument; the inner closure is retained too), both partial-application envs use the standard `{ size, capture0, ... }` layout with 8-byte slots, and the closure carries a capture descriptor so `lin_closure_release` drops them. Cost: a callback that was handed on whole (a keeper called with a fresh closure) now pays one retain/release pair it used to move; every callback that is only called (`for`, `reduce`, `find`, ...) saves the pair.

**Addendum (stage 9i): the callback-convention analysis is deleted.** With every function-typed parameter borrowed (9h) the inferred per-parameter convention has no consumer: `lin_ir::param_conv`, `LIN_DUMP_CALLBACK_CONV`, `monomorphize::for_each_child_pub` and `test_callback_param_conventions_for_stdlib_sites` are removed. Coverage after 9h, same corpus as 9g (benchmarks, examples and the stdlib modules they import): 33069 classes, 30104 taken (91.0%, was 89.1%); untaken 2965.

**Addendum (stage 9j): audited fresh results.** `box_shell::allocates_fresh_result` gains the concurrency intrinsics `Async`, `Await`, `Timeout`, `SharedNew`, `SharedGet`, `SharedWithLock` and `Request`, and `RUNTIME_FRESH_RESULT` gains `lin_string_from_utf8`, each read against its runtime definition (a promise is boxed into a new shell; `lin_await_promise` copies or moves the settled value out; `lin_shared_new` boxes a private copy; `lin_shared_get` / `lin_shared_with_lock` return a `lin_transfer_clone`, always a new `alloc_tagged`; `lin_worker_request` returns the worker thread's own reply; `lin_string_from_utf8` is `alloc_tagged` or `make_error_tagged` on every path). The return-alias fact is whole-program (`ANY_ALIAS_KEY`): one function that may return its union argument makes EVERY indirect call result in the program unknown, so each audited root un-poisons all the closure calls of programs that import `std/async`. Coverage over the same corpus: 91.0% -> 91.8% (30363 of 33069 classes taken). `LIN_ALIAS_WHY=1` prints the functions whose return may alias a parameter and the first call that made them so. Remaining roots, none audited yet: the stream intrinsics (`StreamRead`, `StreamWrite`, `StreamLines`, ...) and `lin_fs_write_json*`, `lin_jq_query`, `lin_regex_find`, `lin_decimal_*` / `lin_bignum_*`; and genuine aliases (`push` returns its array argument), which keep the guard for good. IR snapshots: `lin_tagged_release` +1 in three functions (a result the lowerer used to leave to a guarded free is now released by the pass).

**Addendum (stage 9k): the return-alias fact is computed over the whole program before any module is finished.** Most of what was left untaken was one fact: an indirect call's result is only a fresh owned box when no function of the PROGRAM may return an alias of its union parameter, and an import (the stdlib `for` / `map` / `reduce` ... that call a callback) is compiled before the user code whose closures it calls, so every indirect call in every imported module was an unknown (about 900 classes and 500 `*IfDistinct` guards over the corpus). The pipeline is now two-phase: `Codegen::lower_import_ir` lowers each import (ownership conventions, representation inference) and keeps the IR; the entry module is lowered; `box_shell::whole_program_alias_facts` sweeps every module (assuming no aliasing; if one function aliases, once more with every indirect call aliasing); then `finish_import_from_ir` and the entry module run `resolve_guarded_shell_frees`, `rc_insert` and the rest with `closed_world = true` against those facts. Together with the audited roots (stream family, `lin_fs_write_*`, `lin_jq_query`, `lin_regex_find`, `lin_http_fetch_with`, template, UDP / TCP, decimal / bignum, csv streams: each read against `lin-runtime`, never an argument) coverage over the same corpus (now 34028 classes with the examples added by master) goes 92.2% -> 96.1%: "call that may return its union argument" 906 -> 98, "if-distinct" 509 -> 45. What remains untaken, by size: conversion 432, phi-linked 192, union read 82, immutable global store 64, not single-def 63, union view 61, phi of a non-class value 53, box of a heap value 51.

**Addendum (stage 9l): an unbox whose box is shell-freed is a view of the box.** `Coerce` of a boxed union to a heap payload (`Unbox`, `Borrowed`) used to leave the class to the lowerer whenever the lowerer freed the box's SHELL alone (`FreeBoxShell`), which hands the payload's reference to the unboxed alias: the generic `slice` / `unique` / `append` / `prepend` / `sort` of `std/array` end this way (`lin_array_slice_dyn` result, unboxed, shell freed). `conv_def` now gives the alias `Def::View(box)`: when the box's class is taken the pass replaces the shell free with the box's own end (the box stays alive to the view's last use, a consumed view retains first, the box is released in full); when it is not, the view is not taken either (`view-linked`) and the lowerer's hand-off stands. Coverage over the same corpus: 96.1% -> 97.2% (33062 of 34028 classes; conversion 432 -> 167); with 9m 33131 (97.4%). Tried and reverted: giving `SealedArrayBox` / `SealedRecordBox` results `Def::Owned` (a use after free in `sortBy`: those boxes are a different ownership shape). `LIN_RC_INSERT_WHY=1` now also prints each conversion left to the lowerer with its kind. Remaining untaken, by size: conversion 167, phi-linked 138, call that may return its union argument 98, union read 82, immutable global store 64, not single-def 63, union view 61, phi of a non-class value 53, box of a heap value 51, if-distinct 45.

**Addendum (stage 9m): a module-level global takes over the reference it is given; what is left of the lowerer's RC.** Codegen stores into a module global with a plain store, mutable or not, and an immutable `val` exists only in the entry module, whose scope outlives the program, so the lowerer's reference for it is never released: the store is a CONSUME. `GlobalValSet` is now `Use::Consume` for the pass in both cases (the last use moves the token into the global, an earlier one retains first), which takes the "immutable global store" classes of concrete heap values (strings, arrays, records, closures; a boxed UNION stored in an immutable global stays with the lowerer: the exact verifier's alias-box state does not model the whole-box consume), 96.1% -> 97.4% together with 9l; `rc_exact` counts an immutable store as a consume for a class the pass took (`LinFunction::rc_taken`) and still not for the lowerer's own, whose reference it never sees released. `LIN_RC_INSERT_STATS=1` now also prints `[rc-residual]`: how many RC instructions in the final IR sit on temps of taken classes and how many on all others (the lowerer's hand-placed RC), and how many self-tail-calling functions drive a parameter slot through the heuristic back edge instead of the exact protocol. Over the benchmarks, examples and the stdlib they import: 17116 RC instructions on taken classes, 1343 (7.3%) left to the lowerer; 260 self-tail-calling functions, of which exactly ONE still uses the heuristic back edge (`step` in `benchmarks/compare/records`, whose merged `if` type is the degenerate union `State | Named(State)` of one packed record: a `Coerce` between two spellings of the same packed layout, plus a phi, that the pass does not yet treat as an alias). The lowerer's hand-placed RC sites (`register_owned`, `own_for_read`, scope-exit releases, `CloneBox` / `FreeBoxShell*` placement) are therefore dead code for 93% of what they emit and live for the rest; they are not deleted here because which site feeds which class is only known after the pass has run, so they stay as the residual, and the TCO guards in codegen (`emit_tco_release_old` / `emit_tco_release_final`, the entry-pointer guard) stay as the residual for that one function.

**Addendum (stage 9n): design, a conservative fallback in the pass so the lowerer emits no RC (not implemented).** Goal: `rc_insert` handles every class. A class it cannot model precisely gets an always-sound fallback instead of being left to the lowerer's hand-placed RC. The lowerer then emits no Retain / Release / CloneBox / FreeBoxShell*, and every hand-placed site and the TCO heuristic guards can be deleted.

State (benchmarks + examples + imported stdlib): 97.4% of 34028 classes taken; 7.3% of RC instructions (1343 of 18459) sit on untaken classes; 1 of 260 self-tail-calling functions uses the heuristic back edge.

What a class needs to be sound. A class is the set of temps sharing one count. Three things have to be right: (D) the DEFINITION: does the producer hand the function a +1, a borrowed view, or an alias of something it does not own; (U) every USE: borrow or consume; (E) the END: the release placed after the last use on every path.

The fallback, per part:
- Uses (a use-side fallback). An unknown use is a consume after a retain: sound for any callee that either takes the reference or ignores it only if the callee actually consumes; if the callee only borrows, the extra retain is a LEAK, not a UAF. So the use-side fallback is "retain before, and the callee is assumed to consume" only for callees known to consume; for an unknown callee the sound choice is the OPPOSITE (borrow, and keep the class alive across the call). The two cannot be chosen without the callee's convention. For the unaudited runtime symbols and intrinsics (union argument of a runtime symbol, worker, unaudited intrinsic: about 40 uses over the corpus) the convention is in `lin-runtime`, so these are audits, not a fallback.
- Ends. Release at the last use on every path, and at scope exit for a class live around a loop: the pass already does this for every taken class.
- Definitions (a definition-side fallback, which is a different thing). The fallback "retain at every def and every borrowed read" is sound exactly when the def is a BORROW. It leaks for a def that is already a +1. A def of unknown ownership has no sound uniform rule; it needs either the producer's convention (an audit) or a runtime guard.

Per untaken reason (counts over the same corpus), what the fallback would be and whether it is sound:
1. call that may return its union argument (98; indirect calls in programs whose program-wide alias fact is true because a closure returns `push(arr, x)` of its parameter, plus a few direct calls). The result is either a fresh +1 or the caller's own argument box. SOUND ONLY WITH A RUNTIME GUARD: the pass emits `ReleaseIfDistinct(result, arg)` / `FreeBoxShellIfDistinct` itself (the rewrite machinery already exists for taken classes), and treats the result as an owner of "at most one reference, equal to the argument's when the pointers are equal". This is the lowerer's guard, moved into the pass.
2. conversion (168): identity conversions between spellings of one packed layout (`State | Named(State)`, sum-node variants: ~100) are ALIASES (a rule, not a fallback; I tried a repr-equality alias rule for the `step` function and it did not take that class, so the shape needs a closer look); fresh sealed array / record boxing (`SealedArrayBox`, `SealedRecordBox`, Fresh) gave a use after free in `sortBy` when modelled as an owned result: the box materialises into the payload of an array the lowerer then frees through a shell hand-off, which is shape 5 below.
3. union read / union view (82 + 61): a boxed union read out of a container (`Index`, `FieldGet`, a mutable `GlobalValGet`, or the result of a `Binary` on unions) is a borrowed pointer into the container which the lowerer `CloneBox`es before anything may free the container. The fallback is sound and simple: `CloneBox` at the def (retain at every borrowed read), release at the end. Cost: one clone per read the pass could not prove live; the hot cases are already views.
4. not single-def (63): a temp assigned more than once (loop-carried values). Sound fallback: at each def release the previous value if the path holds one (static, from liveness), retain/own the new one. Needs per-path "held" state; the pass already tracks a count per path for taken classes with one def, so this is an extension of that bookkeeping, not a different mechanism.
5. box of a heap value / alias box with an unaudited use / shell hand-off (51 + 8, and the `unbox` hand-off that 9l took only for classes that are taken): a box whose payload ownership moves with the shell (`FreeBoxShell` frees the shell alone and the alias inherits the payload's reference, or the opposite, a box that owns its payload and is released in full) is decided in the lowerer by what it does with the box afterwards. A uniform rule "box = shell + payload, release both" leaks when the lowerer already handed the payload to an alias, and "shell only" frees a payload someone else holds. THIS IS THE SHAPE A UNIFORM FALLBACK CANNOT MAKE SOUND: both choices are wrong for some consumer, and the consumer's convention is exactly what the lowerer's scheme encodes per site. The fix is a model (the AliasBox class, extended to every consumer), not a fallback.
6. phi-linked (133) and view-linked: cascades; they shrink as their parents are taken.
7. immutable global store of a union (7): the exact verifier's alias-box state does not model a whole-box consume into a global; a model gap.
8. worker, freeze, if-distinct (22 + 10 + 45): audits (`Freeze` of a non-box returns its argument; the worker transfer takes ownership across a thread).

Conclusion: the definition-side fallbacks for borrowed reads (clone at the read) and loop-carried values (release the old value at each redefinition), shapes 3 and 4, are sound and cheap, and the use-side fallback (retain, then consume) is sound only where the callee is known to consume; a runtime-guarded fallback (1) is sound with the guard emitted by the pass; the box-shell hand-off (5) cannot be made sound by a uniform rule and has to be modelled per consumer; the unaudited intrinsic / runtime conventions (2, 8) are audits. So "no RC in the lowerer" is reachable only by taking 1 to 5 as models, in that order of cost; a flag that makes the lowerer stop emitting RC before they are modelled leaks or frees wrongly on exactly the classes listed.

Plan (each stage is a PR with the full gates and an A/B):
1. Pass-side fallbacks for shapes 3 and 4 and the guard for shape 1, behind `LIN_RC_INSERT_FALLBACK=1` (off by default); coverage target 99%+, the lowerer unchanged.
2. A debug switch `LIN_NO_LOWERER_RC=1` (exactly the value `1`) that, after the pass has analysed each function it ran on, drops the lowerer-emitted RC instructions on the classes the pass did not take (an untaken `CloneBox` becomes a plain `Copy`), to measure the remaining dependence (the classes that still leak / fail are exactly the shapes without a model).
3. Model shape 5 per consumer (AliasBox for every Box consumer, full-release box as the alternative, selected by the same positive check `owner_boxes` uses) and audit 2 and 8.
4. Default the flag on when the corpus and the matrix are green; then delete the lowerer's RC emission and the TCO heuristic (including `tco_owns`, the entry-pointer guard and the `fresh` bookkeeping that only the heuristic reads).

**Addendum (stage 9n, measurement): `LIN_NO_LOWERER_RC=1`.** The switch drops, after the pass has analysed the function, every RC instruction the lowerer placed on a temp the pass did not take (`rc_insert::run`), so what still fails is exactly what depends on the hand-placed RC. Results with the switch on (the corpus has no failure with it off): `lin test` over stdlib, examples and `crates/lin/tests`: all 84 files pass without a sanitizer; under ASan one file fails with a heap use after free, `crates/lin/tests/sumtree/ast.test.lin` (`eval` over the recursive sum type: a borrowed child read whose reference the lowerer pins). The per-repetition leak matrix (`boundary_fuzz_leak_matrix`, empty with the switch off) lights up for NULLABLE RECORD and SUM shapes in almost every crossing kind: `P | Null`, `{ ... } | Null`, `W | Null`, `E | Null` (arr, capvar, closure, filter, gid, id, map, mapiter, rec, reduce, tail), `P`, `N`, `W`, `E` (filter, map, rec), and two of them (`P | Null` via `id` and `gid`) corrupt the heap (a double free: "unaligned fastbin chunk"). THE COVERAGE FIGURE IS NOT THE WHOLE STORY: a raw nullable record (`R | Null`), a sum node and a flat scalar array are not class temps at all (`managed_ty` excludes them, "they have their own null-guarded conventions and stay with the lowerer"), so the "97.4% of classes" counts only plain heap pointers and boxed unions; every nullable-record and sum-typed value, hot in the benchmarks, is entirely the lowerer's. Deleting the lowerer's RC therefore needs those value kinds added to the pass as classes first (null-guarded retain / release, the sum node's `lin_sumnode_release`, the sealed `lin_sealed_release_self`), which is the larger piece of work and the real blocker; the fallback of the previous addendum covers only the classes that are already in the table.

**Addendum (stage 10a): raw nullable sealed records are classes.** `managed_ty` now includes `TypeClass::NullableRecord` (`R | Null` held as one nullable `*sealed_R`): the pass's tables already describe its definitions (projection / conversion results, field and element reads, phis, calls) and uses, and the `Retain` / `Release` it emits are already null-guarded by codegen's packed-representation dispatch (`lin_rc_retain` inline, `lin_sealed_release_self`). The corpus, the exact verifier and all 1710 integration tests pass with it taken. The measurement switch was tightened first (`LIN_NO_LOWERER_RC=1` exactly; it drops the lowerer's RC on untaken classes only in functions the pass ran on, rewrites a `CloneBox` to a `Copy` only when BOTH its source and its result are untaken (a taken result is released by the pass, so a `Copy` there would free the shared box), keeps `instr_spans` in step, and the residual is counted before stripping; functions skipped by `LIN_RC_INSERT_ONLY` / `SKIP` are excluded from the counts). The first measurement, made before the `CloneBox` condition was corrected, reported 11 dirty leak-matrix rows and four heap corruptions; those came largely from the switch itself freeing boxes the pass also released. With the corrected switch the leak matrix is empty (no leaking or corrupting row) and the one remaining finding is an output mismatch in the `Int32 | Null` via `reduce` cell (chain-free versus chain, oracle 1/6), to be diagnosed in the next stage.

**Call-leaves-heap rule.** A borrowed view (a field or element read out of a container) normally pins its own reference when any `Call` runs while it is live, because the callee might store into the container and free what the view points at. A `Call` no longer pins views when the callee is a function of the module being compiled (`Direct`, or a `Named` call whose name exactly one function bears) that provably cannot do that: `rc_elide::Writes::heap_mutators` is the set of functions that contain a `FieldSet`, `IndexSet`, `GlobalValSet` or `CellSet`, an intrinsic that is not purely borrowing (or that is handed anything that can hold code), or a call whose target is unresolved (indirect, imported, a runtime symbol, a duplicated name), closed over callers. Soundness: only a store, a slot or cell write, or code the analysis cannot see into can mutate or free a container's contents; a Lin callee otherwise only borrows its arguments (no call consumes a Lin argument), and a closure can only run through an indirect call or an intrinsic, both of which seed the set. A view whose container the call itself consumes (the runtime `lin_strbuf_*` symbols, which are unresolved anyway) still pins. Raw nullable-record reads out of a container the pass does not manage (a sum node) are left to the lowerer until sum nodes are classes, so they cost no extra retain. Unit tests: a pure callee leaves the view unpinned; a callee that stores through something it calls, an indirect callee, an unresolved symbol and a shared name each pin.

Coverage over the same corpus (34043 classes now): 97.4% taken.

**Addendum (stage 10b): sum nodes and nullable sum nodes are classes.** `managed_ty` takes `TypeClass::Sum` and `TypeClass::NullableSum` (`*SumNode`, null-guarded for the nullable form; codegen's `lin_sumnode_release` already guards null). Two shapes needed modelling: (1) a `MakeObject` that builds a sum node takes over each of its Sum / NullableSum children (`Use::Consume`; the lowerer's transfer, with no retain at the store), unlike a record or map literal, which retains what it stores; (2) a sum node passed to `lin_box_sumnode` is `Use::Unknown`: that box takes no reference of its own, the node's +1 moves into the box and the lowerer ends it, so the class stays with the lowerer. The call-leaves-heap rule (10a) is extended to a whole-program fact (`box_shell::heap_mutator_facts`, keyed `HEAP_FACT_PREFIX + name` in the same map as the return-alias facts): a call of ANOTHER module's function, or of the runtime, no longer counts as a clobber when the function provably mutates nothing (the least fixed point over the program's call graph; a store, a non-borrowing intrinsic, an indirect call, or a call of a symbol no module defines is a mutator). A call of a `lin_*` runtime symbol whose arguments are all scalars or strings is a leaf (it is handed nothing a view into a container could point at, and no code). Without this, stdlib calls (`parseInt32` in the interp benchmark) pinned every view across any caller, adding a retain/release pair the lowerer's borrow never paid. Unit test: `whole_program_heap_facts_follow_calls_across_modules_and_trust_leaf_runtime_symbols`. Sum nodes' recursion and raw `Sum` temps produced by calls still reach the pass only where their definitions are modelled; the leak-matrix and A/B numbers are in the PR.


**Addendum (stage 10c): the phi and conversion groups.** Over the coverage corpus (benchmarks, the compare workloads, examples; `LIN_RC_INSERT_STATS=1`) master left 698 of 34849 classes untaken (98.00%): phi-linked 151 (most of them rooted in a conversion), conversion 87, union read 84, not single-def 69, phi of a non-class value 61, union view 61. Phi-linked is a cascade: a phi and its incomings are taken together, so the phi group is finished by modelling its ROOTS. Five facts, each read off codegen:
(1) *A `null` literal flowing into a phi* of a managed class is an immortal class of its own (a null pointer: the runtime's clone, release and shell free of null are no-ops).
(2) *Fresh projections.* `SealedRecordBox` (a sealed record materialised into a map, or a map projected into a sealed record), `NullableRecordProject` (a record, map or box projected into a raw nullable record) and `SumReproject` (a value re-projected into a `*SumNode` layout) build a new +1 value and only read their source (`sumnode_project_from_boxed` retains a kept-packed node it unwraps), from a managed source or a boxed union one. A `*SumNode` re-projected into a boxed union / `AnyVal` / generic (`conv_sumnode_source`: materialise, then `box_map_of`) is an owned box, when the source's repr really is a `SumNode`.
(3) *A box of a sealed record* (`lin_box_record`) retains the record: the box is an owner (as `union_def` already said) and the record's use is a borrow, not an unknown conversion.
(4) *An identity `Coerce` between two spellings of a boxed union* (`T` -> `T | Null` in the generic `find`) was already one class in the union-find; its use is now a borrow of that class instead of an unknown.
(5) *A retaining `CloneBox`.* A `CloneBox` of a packed value (`*SumNode`, nullable sum node, sealed or nullable record) or of a concrete heap value is codegen's `lin_rc_retain` of the same pointer: the pass makes it an alias of its source (one class) and, when it takes the class, rewrites it to a `Copy` and places its own retain where one is needed.
(6) *Arithmetic on a boxed operand* (`Binary` with a boxed-union operand type and a boxed lhs, `+ - * / %` and the bitwise operators) returns a new scalar box (`lin_tagged_arith`, or unbox / compute / `box_value`) and only reads its operands: an owned union.
Coverage after: 34585 of 34902 classes (99.09%; 317 untaken). What is left: not single-def 69, union view 61, union read 26, a call that may return its union argument 24, a union stored by an element store 23, worker 22, a container of an unmanaged borrowed read 16, if-distinct 12, freeze 10, phi-linked 6. With `LIN_NO_LOWERER_RC=1` the integration suite goes from 122 failures to 53. Unit tests: `a_retaining_clone_of_a_sum_node_is_an_alias_of_its_source`, `a_sealed_record_materialised_to_a_map_is_owned_and_its_source_only_read`.

**Addendum (stage 10d): not single-def and union view.** Five facts:
(1) *Not single-def was dead temps.* All 69 were temps in `temp_types` that no instruction or terminator names (a self call rewritten to a `TailCall` leaves its result temp behind): classes with no definition at all. Only temps a parameter, an instruction or a terminator names are classes now.
(2) *A borrowed union read through `Copy` / `Bind`.* The instant-read test for a `box_parent` read now follows the read's `Copy` / `Bind` aliases (the same pointer): every member's uses must be instant reads, and all members borrow the container.
(3) *Quiet union views.* A borrowed union read (`Index`, `FieldGet`, `SealedArrayFieldGet`, `BoxedArrayFieldGet`) whose alias group is never retained, released, or stored by `MakeArray` / `IndexSet`, and which passes the instant-read test above, holds nothing: the container's liveness keeps it valid. The pass takes it as `Def::Stable` instead of "union view".
(4) *A guarded release of a scalar.* Codegen emits nothing for `ReleaseIfDistinct` when `val` is not a pointer (a scalar element of a combinator loop), so it is not a use of either operand.
(5) *A boxed union stored into a map or an open object* goes to `lin_map_set` / `lin_map_set_int` / `lin_map_set_tagged_key` as is. These copy the tag and retain the payload, so the store is a borrow (previously "a union stored by an element store").
Coverage after: 33265 of 33406 classes (99.58%; 141 untaken; the corpus total moved with the master merge). What is left: a call that may return its union argument 23, worker 22, a container of an unmanaged borrowed read 16, if-distinct 11, freeze 10, a packed record stored by an intrinsic 10, a union argument of a runtime symbol 9, an immutable global store of a union 7, union read 7. With `LIN_NO_LOWERER_RC=1` the integration suite goes from 53 failures (stage 10c) to 51. Unit tests: `a_boxed_union_stored_into_a_map_is_only_read`, `a_temp_no_instruction_names_is_not_a_class`.

**Addendum (stage 10e): returned unions, workers and freeze.** Three runtime audits and one convention, now checked:
(1) *`fromJson` returns a fresh box.* `lin_from_json` returns a rebuilt value, `lin_tagged_clone` of its input (a new box, or a cached static scalar box nothing frees) or a new decode `Error`, never the input box. It is in `box_shell::allocates_fresh_result`. It was the only root of "a call that may return its union argument" in the corpus. Every closure was treated as possibly aliasing because one function (`decode` in `__stops`) returned `FromJson` of its parameter. With that root gone no function may alias, the guarded shell frees become plain frees, and the 23 "call that may return its union argument" and 11 "if-distinct" classes are gone.
(2) *`worker` borrows its closures.* Since #403 `lin_worker_new` deep-copies the closures' captured state and does not retain the closure structs. The convention table said `Own, Own`; it now says `Borrow, Borrow`, which is what the lowerer already does (retain, call, release).
(3) *`freeze`* is modelled from codegen's branches (`box_shell::freeze_result`). A boxed union comes back as a new box over the now immortal payload (owned). A closure comes back as the same pointer with its own retain (owned). Anything sealed in place (a heap value, a sum node, a nullable record) comes back as the same pointer, now immortal.
(4) *A callee returns an owned box,* and `rc_exact` now checks this on its own. Returning a boxed union the function holds only as a view (a parameter or a borrowed read, retained or not) is an error. A `Retain` of a box takes the payload's reference, not a second shell, so the caller would free that shell twice. `rc_insert` already returns a new box (`CloneBox`) for a borrowed union it returns.
Coverage after: 33353 of 33406 classes (99.84%; 53 untaken). With `LIN_NO_LOWERER_RC=1`, 50 integration failures. Unit tests: `a_returned_borrowed_union_parameter_is_a_new_box`, `the_exact_verifier_flags_a_returned_borrowed_shell`, `freeze_results_follow_codegen`.

**Addendum (#519): a view lives only while its container is unchanged.** A borrowed read (`v = m["a"]`: a field, element or key read that takes no reference) points at the value the container's slot holds. A store over that slot frees the value, so the read is only valid while nothing can change the container: a direct store through it, or a call or closure that stores through an alias (`m` a module `var`, a map handed to the callee, a captured map). Before this change, three places ignored calls:
- the insertion pass's instant borrowed-read rule (`box_parent`, and the quiet reads of stage 10d), which only kept the container alive;
- `rc_elide`'s elision of the lowerer's `CloneBox` of a read (`clonebox_src_invalidates`), which only looked at direct writes;
- the exact verifier, which modelled every borrowed read as an unlinked `View(0)`.

The rule now, in each place:
- *May change the container* means one of: a store through a value that may be it (the same pointer, or, for a container that is not local, the same or a loose static type); a cell or module-slot store; a call not proven to leave the heap alone (`Writes::call_leaves_heap`); or an intrinsic that is handed the container at an `Inout` / `Own` position, or that runs code it is handed as a callable (`intrinsic_arg_runs_code`: a closure, stream, iterator, handle, shared cell or promise, or a union with such an arm; an element that `Push` or a read only stores or reads, even one that contains a closure, is never called). The exceptions are `Parallel` and `Race`, which run the thunks or promises in their array argument. They are safe without the predicate covering arrays because a worker runs on deep-copied state and the caller blocks until it finishes, so no container the caller can see changes under it. A container allocated in the function that never leaves it (no call, closure, store, phi or return sees it) is changed only by stores through it. A read of a module slot or cell is not a container read: only an assignment of that variable frees it (the existing slot-write rule).
- `rc_insert` does not treat a read as an instant borrow when such an instruction runs while the read (or a `Copy` / `Bind` of it) is live.
- `rc_elide` keeps the clone across such an instruction. It also keeps the `Retain` / `Release` pair of a retained field or element read that is live at such a call. The pair search walks only the post-dominator chain, so it missed a call in a loop body or in one arm of a branch; the check uses liveness and sees every block.
- `rc_exact` links each borrowed read to its container. A read that holds no reference of its own (`View(0)`) and is live (it or any `Copy` / `Bind` / aliasing `Coerce` of it) at, or used by, such an instruction is an error (`exact-view-clobbered`). This predicate is written separately from the pass's. It applies to the classes the pass took (`rc_taken`). The lowerer's hand placement of the rest is not held to it, and goes when every class is taken.
- All three judge a call's heap effects with the same facts. `rc_insert::run` records the whole-program facts it is given on the module (`LinModule::heap_facts`), and `Writes::build` uses them. Before, `rc_elide` and the verifier treated every call to another module as a heap write while the pass trusted the facts.
- The verifier is therefore not independent of the pass on call effects: it shares `Writes` (with `heap_facts`), the intrinsic convention table and `intrinsic_arg_runs_code` with `rc_insert`. A wrong fact there (a call recorded as leaving the heap alone when it writes) misleads both, and the exact verifier will not catch it. What it does check independently is the accounting: which reads are views, their links to containers, and their liveness. Its own source of truth for call effects would mean a second whole-program effect analysis; the shared facts are instead audited where they are made (`imported_pure`, `heap_mutators`, the convention table's unit tests).

Cost: the dynamic allocation count (the leak-count runtime's `total_allocs`, which counts every clone) is unchanged on 43 of the 44 benchmarks. `worker_roundtrip`'s count varies by a few allocations from run to run (282951 to 282956 on either compiler), because its threads interleave differently. The IR snapshots show no new retain, release or clone in any benchmark. Unit tests: `the_exact_verifier_flags_a_view_used_after_a_call_that_may_change_its_container`, `a_clone_of_a_read_is_kept_across_a_call_that_may_change_the_container`, `a_retained_field_read_live_across_a_call_in_a_loop_keeps_its_pair`; integration test `test_borrowed_read_survives_a_call_that_changes_its_container`.

**Addendum (stage 10g): the audited tail.** Each of these was read against its definition in `lin-runtime` or codegen:
- **Runtime symbols that only read their union arguments** (`RUNTIME_BORROWS_UNION_ARGS`): the regex calls, `lin_stream_for`, `lin_fs_write_json{,_compact}` and `lin_http_fetch_with`.
- **Runtime symbols with fresh results** (`RUNTIME_FRESH_RESULT`): `lin_regex_find_all`, the process calls, and `lin_map_raw_{key,value}_at`.
- **`lin_stream_for` borrows its body closure.** It retains the closure itself (`retain_closure`), so the exact verifier checks it like a Lin callee.
- **`Push` of a packed record never takes over the record's reference.** A packed sealed array retains the struct. A tagged array stores a map materialised from it. The dynamic path pushes a retaining box and frees the box.
- **A partial application owns its arguments** (#399: codegen's `own_partial_arg` retains each one, or clones a union box). The caller only lends them, so a call that may build one is an ordinary call.
- **`lin_box_sumnode` takes over the node's reference.** The node is consumed into the box.
- **A union module slot takes its box whole, mutable or not.** Codegen stores the pointer and releases the old box on the next store. The exact verifier now consumes the whole box at a global store, and records immutable union stores in `consumed_global_slots` as well. A read of a mutable slot is a view of the slot, handled like a union cell read: never pinned, and the class stays with the lowerer if it is consumed.
- **A raw nullable record or nullable sum node boxed into a boxed destination is a new box** (`conv::repr_box_is_fresh`, which follows the order of codegen's `conv_nullable_{record,sum}_source` executors). The source is only read.

Coverage after: 34053 of 34062 classes (99.97%; 9 untaken).

**Addendum (stage 10h): object rest, a union stored into a dynamic container, and the generic `max` / `min` merge.** Three shapes that only the `LIN_NO_LOWERER_RC=1` integration suite reached (the coverage corpus has none of them, so its figure is unchanged), each read off codegen and the runtime:
- **`ObjectRest` (`{ a, ...rest }`) is an owned box that only reads its source.** Codegen allocates a new map (`lin_map_alloc`), copies the kept entries with `lin_map_copy_except` (each through the retaining `lin_map_set{,_int}`) and boxes the map with `lin_box_map`, which takes no reference of its own. A packed record or boxed source is first materialised or forced into a transient map that codegen releases after the copy. `rc_insert` defines the result `Def::Owned` and its source `Use::Borrow`. `rc_exact` defines it `Held(1)`.
- **A boxed union stored into an `AnyVal` / union container is a borrow.** Codegen's `TypeVar | Union` arm of `compile_ir_index_set` dispatches on the key and the container at run time. Every branch leaves the caller's box alone. An array slot gets a `lin_tagged_clone` that `lin_array_set_owned` consumes (`emit_array_set_owned_box`). A map or record slot goes through the retaining `lin_map_set{,_int}` or the record setter. This removes the last "a union stored by an element store" root. The exact verifier already treated the store as a borrow, because `consume_if_heap` skips unions.
- **A guarded shell free against a merge of fresh clones is a plain shell free.** The generic `max` / `min` (`arr.reduce(arr[0], (acc, x) => if x > acc then x else acc)`) inlines the lambda over a boxed accumulator. Each arm of the `if` is a `CloneBox` of a boxed union, and the lowerer frees the accumulator's box with `FreeBoxShellIfDistinct { val: acc_box, other: merge }`. `lin_tagged_clone` returns a new shell, or the same pointer only for a cached static box, which `lin_tagged_free_box` ignores. So such a merge (`rc_insert::fresh_box_merges`, computed once per function: a boxed `Phi` whose every incoming is a `CloneBox` at a union type) is never the same live box as a `val` that is neither the merge nor one of its incomings (compared by alias root), and the guard always frees. (A `CloneBox` at a non-union type retains and forwards the same pointer, so it does not count.) `is_unconditional_shell_free` now accepts this form as well as the scalar-`other` form. Both operands are borrows, and the pass strips the guard of a taken class and ends the class itself. `ReleaseIfDistinct` / `ReleaseRawIfDistinct`, and a guarded free against any other `other`, remain "if-distinct".

With `LIN_NO_LOWERER_RC=1` the integration suite goes from 11 failures (on top of the conversion classes, #550) to 7. `test_generic_max_min_do_not_leak`, `test_rest_binding_interpolation_non_scalar`, `test_anyval_int_key_union_value_set_balanced_no_leak` and `test_s7_record_with_nullable_function_and_anyval_fields_is_packed_and_correct` now pass. Found on the way, not taken here: a field bound by destructuring an `AnyVal` (`val { "a": x } = o`) is a `FieldGet` ("union read") that nothing releases, with or without the lowerer's RC, so it leaks one box per destructure. Unit tests: `an_object_rest_is_owned_and_only_reads_its_source`, `a_guarded_shell_free_against_a_merge_of_fresh_clones_is_taken`. Leak-count test: `test_rest_anyval_union_store_and_generic_max_min_do_not_leak_per_iteration`.

**Addendum (stage 10i): the stream terminals' outcome, and unions handed to audited runtime symbols.** Over the gate corpus (`scripts/rc-untaken-check.sh`: `lin test` over `stdlib/`, `examples/`, `crates/lin/tests/*/` and the RAPTOR Lin sources) 369 of 169533 classes were left to the lowerer. Three reasons, 298 of them, were one question each, and they are the reason `LIN_VERIFY_RC=exact` reported 12 exact-leaks in `stdlib/csv.test.lin` with `LIN_NO_LOWERER_RC=1`:

- **A stream intrinsic's boxed result is an owned reference of the function's own** (`rc_insert::result_is_own_reference`). `union_def` would only call an `Own`-returning intrinsic result owned when `box_shell::allocates_fresh_result` listed it or no argument of it was a boxed union — and a `Stream` IS a boxed union, so `reduce` / `find` / `some` / `every` / `while` / `sliding` / `pairwise` / `intersperse` / `zipWith` / `dedup` were all unknowns ("union intrinsic result", 22). Each was read in `lin-runtime/src/stream.rs`: the adapters return `StreamBox::new_boxed` on every path, having taken their own reference to what they keep (`own_upstream` retains the upstream, `lin_tagged_clone` the boxed separator / array, `retain_closure` the closure); the terminals return `make_error_tagged`, a cached `lin_box_bool` static (immortal), null, or an item `pull_tagged` handed over as an owned +1. `StreamReduce` additionally may hand back the `init` accumulator it was given — but `init` is its one `Own` parameter, so that is the caller's own token moved in and handed straight back: exactly one reference either way. This is deliberately NOT `allocates_fresh_result`, whose question is pointer identity for the caller's `*IfDistinct` shell-free guards (where conservative costs only a pointer comparison) and which `StreamReduce` must therefore stay out of.
- **The container reason follows from it.** An intrinsic whose result is a pointer the pass does not manage marks every argument "container of an unmanaged borrowed read" (44), since the result could point into one. All 44 were the same stream calls: with the result modelled as `Def::Owned` the existing `fresh_union_result` guard applies and the stream, the closure and the outcome are all taken.
- **`RUNTIME_BORROWS_UNION_ARGS` gains 34 symbols** ("union argument of a runtime symbol", 232 — the largest single reason left). Each read against its definition: the CSV stream adapters (`lin_stream_csv_rows`, `lin_stream_csv_records`, `lin_stream_csv_records_projected`: `own_upstream` retains, the projection's column array is explicitly borrowed); `lin_array_elem_sort_cmp` (reads the key array's header and two elements through `array_elem_as_tagged`, a copy with no RC change, and compares with the read-only `lin_tagged_sort_cmp`); `lin_immortalize` (seals the refcount in place — it takes no reference, and the sealed count makes every later retain/release a no-op); every `lin_decimal_*` / `lin_bignum_*` operator (each reads its operands through `borrow` and returns a new `DecimalBox` / `BigNumBox`, string or scalar; the `lin_tagged_release` calls in those files are all in their `#[test]` modules); `lin_jq_query`, `lin_yaml_stringify` and `lin_yaml_stringify_all` (`tagged_to_json` walks the input and only releases the temporaries it makes itself). Taking the symbol also unblocks the *caller's* alias box: a union argument of an unaudited symbol blocks the unboxing audit, so `std/yaml`'s `stringifyAll` was two "conversion" plus two "alias box with an unaudited use" classes on top of the symbol's own.

`rc_exact` needs no new rule for any of these: it already defines an `Own` intrinsic result `Held(1)`, consumes its `Own` arguments and treats a runtime call's other arguments as borrows, so taking the classes puts them under the exact verifier's accounting instead of outside it. Result over the gate corpus: 369 -> 67 untaken (169466 of 169533 taken, 99.96%), all three reasons at 0 ("union read", the fourth of the group, was already 0 there); the benchmarks, which are not in the gate corpus, go to 0 untaken of 35910. `LIN_VERIFY_RC=exact` over `stdlib/` and `examples/` is clean in both modes, `csv.test.lin` included. Leak-count tests in both modes: `test_stream_reduce_outcome_and_its_stream_are_owned_per_iteration`, `test_stream_find_and_some_union_results_are_owned_per_iteration`, `test_union_arguments_of_audited_runtime_symbols_do_not_leak`.

**Addendum (stage 10j): the conversion tail, named closures, and the `minBy` / `maxBy` guard.** The reasons left after 10i, each read off the codegen executor the pass has to mirror:

- **A `*SumNode` narrowed to one of its sealed variant records is an owned +1** (`conv::sumnode_source_is_fresh`), 397 classes and nearly all of the `conversion` reason — most of them `std/test`'s result reporting. The conversion table already called the crossing `SumReproject` / `Fresh`, but the predicate treated a sealed-record destination as unmodelled. Codegen runs `sumnode_project_to_sealed`: it reads the node's payload, retains each heap field as it copies it into a new packed struct (`sealed_construct` with `already_owned: false`) and hands back that struct, leaving the node's own reference with the node. So the destination is `Def::Owned` and the source a `Use::Borrow`.
- **A nullable `*SumNode` narrowed out of its node likewise** (`conv::nullable_sum_source_is_fresh`, the `NullableSumConv` rows): `conv_nullable_sum_source` hands back the same pointer only for a destination of the same tag layout, the recursive `Named` alias, or `Null`; a sealed variant record, an unsealed object, another (nullable) sum layout and a boxed destination are all fresh values built from a borrowed node.
- **A boxed nullable-record projection is fresh** (`conv::nullable_record_projection_is_fresh`, #578 / #613): unboxing a `Boxed` `R | Null` into the raw nullable slot copies the record's reference out of the box, so the result is `Def::Owned` rather than an alias of the box, and `is_alias_coerce` excludes the crossing. Codegen gained the matching ends: `GlobalValSet` / `CellSet` project into the raw slot and release the box, and `MakeArray` frees the leftover shell once every slot has copied it.
- **`MakeNamedClosure` is an owned +1 closure** (20 classes). An imported top-level function or FFI symbol used as a value lowers to `make_closure_struct_desc` over a null env, which allocates a 48-byte closure with `rc = 1`. It was `Unknown("named closure")`.
- **A guarded shell free whose `other` is not a pointer at run time frees unconditionally** (`is_unconditional_shell_free`): codegen's `_` arm calls the plain `lin_tagged_free_box` whenever `other`'s value is not a pointer, which includes a `Scalar | Null` held as the flat `{ i1, i64 }` aggregate, not only a scalar TYPE.
- **`fresh_box_merges` covers a merge of any locally built box.** It accepted a phi of `CloneBox`es; it now also accepts a `Coerce` that boxes a payload which is not refcounted at all (`lin_box_int32`, the null box: fresh, or a cached immortal box that `lin_tagged_free_box` ignores, and never the box of a heap value), and closes over phis of phis. That is `minBy` / `maxBy` over a heap element type: the `for` body's `Int32 | Null` result merges an inner `if` merge with the null box, and the element box's shell is freed against it. Taking it unties the whole tangle in those two monomorphisations at once — the element box (an alias box), the `Str` element read and its container (`view-linked`), the conversion and the merge (`phi-linked`): 20 classes to none.

`LIN_RC_INSERT_WHY=bad` prints an `[rc-bad]` line for every untaken class, with its function, reason and type, which is how each of these was located.

**Addendum (stage 9, the flip): `rc_insert` is the sole source of RC.** The lowerer's hand-placed `Retain` / `Release` / `CloneBox` / guarded frees are now dropped after the pass has analysed each function, on EVERY class rather than only the ones it took; `LIN_LOWERER_RC=1` keeps them, for bisecting a miscompile. (The old `LIN_NO_LOWERER_RC=1` measurement switch is gone: its behaviour is the default. It is still accepted and changes nothing.)

The flip itself is two lines. What made it safe was closing the untaken tail class by class, 787 -> 0 over the gate corpus, and then gating it: `scripts/rc-untaken-check.sh` aggregates the pass's `untaken: {...}` stats lines over the same corpus CI runs the RC verifiers on and fails when the count is not zero, naming each remaining reason, as a CI step. With the lowerer's RC gone an untaken class is an unmanaged value, not a missed optimisation, so a new instruction or conversion whose ownership the pass does not model can no longer slip through as a silent leak.

The last 42 classes were all one shape, "cell read that is consumed": the `{key}_{name}__valref` wrapper an importer calls for a module `val` (`std/decimal`'s `zero` / `one`, `std/bignum`'s, `std/datetime`'s `Sun`..`Sat`). It is `GlobalValGet` of the module's slot followed by `Return`, and a boxed-union read of a mutable slot is a cell view, which may not be consumed. But that `Return` hands the global back BORROWED (the caller's `Call` is `Def::Stable`, and `rc_exact` already dropped the token there), so in such a wrapper (`rc_insert::returns_borrowed`) the `Return` is now a borrow, not a consume. The lowerer had placed no RC there either, so the IR of the union wrappers is unchanged. The plain wrappers (a `String` or array `val`) were already taken, and treating their `Return` as a consume put a `Retain` on every importer read that nothing released: a reference leaked on a global that is never freed. That `Retain` is gone. Unit test `a_borrowed_val_wrapper_returns_its_global_with_no_rc`; leak-count test in both modes `test_imported_union_vals_read_through_borrowed_wrappers_do_not_leak`. The legacy balance verifier (`LIN_VERIFY_RC=strict`, `rc_verify`) also needed one fact for the flipped default: a `CloneBox` whose result is held as the flat `{ i1, i64 }` `Scalar | Null` aggregate copies the scalar out of the box and holds no reference, and since nothing releases it any more (the lowerer's no-op `Release` of it is stripped) it is no longer counted as an owning producer. That was 7 false leaks over the CI strict corpus (`stdlib/random.test.lin`, `crates/lin/tests/flat_map_read/`); ASan agrees there is nothing to free.

**Addendum (stage 9, #708): an untaken class keeps the lowerer's RC.** The flip stripped the lowerer's RC off EVERY class the pass had not taken, so a class it left untaken had no RC at all. The gate keeps the corpus at zero of them, but a program outside the corpus can still have one: #703's review found five in a `match` probe, one in a self-tail-recursive walk and two in a module-level array literal (#707). A silently unmanaged value there is a user-facing risk, so the strip is now per class. `run_fn` returns the temps of the classes it did not take (every temp whose alias root is the root of an untaken class, plus the unmanaged boxes whose payload is one of those, `box_parent`, whose shells the lowerer frees), and `strip_lowerer_rc` keeps the lowerer's `Retain` / `Release` / guarded frees on them and leaves their `CloneBox`es as clones. Those classes get exactly the RC `LIN_LOWERER_RC=1` gives them; every other class, taken or not a class at all, is stripped as before. This is the pre-flip behaviour for those classes rather than a model of their ownership: the lowerer's RC is no better than it was before the flip, and several #707 shapes are wrong with it too. The point is that an unmodelled class degrades to the pre-flip RC instead of to none.

Each untaken class is also reported, one `warning: [rc-untaken] function `f`: rc_insert does not model the ownership of a `T` value (reason); keeping the lowerer's RC for it` line on stderr, in a debug build of the compiler and under `LIN_RC_UNTAKEN_WARN=1` in any build (`=0` silences it). A release build stays quiet by default, because the warning is about the compiler, not about the user's program. The stats line `scripts/rc-untaken-check.sh` reads is unchanged, so the gate reports the same counts. The script now also fails when a corpus file fails to compile (its classes would otherwise drop out of the count), and its help names `LIN_RC_UNTAKEN_WARN=1` / `LIN_RC_INSERT_WHY=bad` (`=1` lists only the array classes).

Same review: `fresh_box_merges` accepted any `Coerce` whose source was "not refcounted and not managed", which also admits a boxed union, a generic, a `Named` or a stream carried as the same box. That was safe only because an identity crossing joins the source's alias root, so it is now tightened to what the comment says: a `Box` of a scalar-class source (`lin_box_int32` & co., the null box) or a `FlatUnionBox` of a flat `Scalar | Null`.

**This fallback is a stepping stone.** It is one set (`untaken`) threaded from `run_fn` to `strip_lowerer_rc`, plus `untaken_warn_on` / `warn_untaken`. When stage 9 item 8 deletes the lowerer's RC emission there is nothing to fall back to: delete the set and the strip with it, and turn `warn_untaken` into a compile error (an internal compiler error naming the function, type and reason), or make an untaken class impossible by construction. The gate already keeps the corpus at zero, so that change should not fail any test.

Tests: unit `an_untaken_class_keeps_the_lowerers_rc_through_the_strip`; integration `test_untaken_classes_keep_the_lowerers_rc` (a `match` over a union and a nullable record, a self-tail-recursive walk with a string accumulator and a module-level array literal, with `LIN_RC_INSERT_CLASSES=0/2/5` forcing all or some classes untaken: the same output, live allocations flat with the leak-count runtime, ASan with leak detection clean) and `test_untaken_classes_are_reported_by_function_and_type`. Before this change, `LIN_RC_INSERT_CLASSES=0` in the default mode left every value of a program unmanaged.

**Addendum (stage 9 items 8-9, #723): the lowerer's RC is deleted; an untaken class is an internal compiler error.** The lowerer no longer emits any `Retain`, `Release`, `CloneBox`, `FreeBoxShell*` or `Release*IfDistinct`. A `debug_assert` in `FuncBuilder::emit` enforces this. The ownership registry that placed them is gone too: `scope_owned`, `scope_box_shells`, `borrowed_packed`, `escape_alias`, `register_owned`, the scope push/pop/keep machinery, `transfer_into_container`, `own_for_read` / `own_for_store`, `release_owned_for_tail_call`, `retain_borrowed_tail_args`, the per-site shell frees and the lowerer's ownership drift check (`ownership_drift_check`). Gone from `rc_insert` are `strip_lowerer_rc`, the #708 `untaken` fallback set, `warn_untaken` / `LIN_RC_UNTAKEN_WARN`, the `[rc-residual]` stats line, and the `LIN_LOWERER_RC` / `LIN_NO_LOWERER_RC` switches. Compiling a class the pass does not take now fails with "internal compiler error: the ownership pass (rc_insert) does not model N value(s)...". The message lists one line per class with the function, the value's type and the reason. The pass returns the classes (`Stats::untaken`) and the driver turns them into `CompileError::Internal`, so the error fails only that file: `lin build` exits 1 and `lin test` reports the file as a compile failure and runs the rest. `LIN_RC_INSERT_STATS=1` prints the counts first and changes nothing else, so a binary with an unmanaged value is never linked; that stats line is what `scripts/rc-untaken-check.sh` reads. `LIN_RC_INSERT_FORCE_UNTAKEN=<substr>` marks every class of the matching functions untaken, for the test of this path. The gate's corpus includes the inline programs of `crates/lin/tests/integration.rs` (`scripts/extract-inline-programs.py`); a rejected program there is not a failure, but an untaken class is.

Some of the pass's analysis had used the lowerer's RC as evidence, and some shapes had only ever been left to it. These models replace it:

(a) **`box_shell::returns_alias` follows calls only.** A returned parameter or phi incoming is CloneBoxed by the pass, so a function hands back its union argument only through a call or intrinsic result that forwards it.

(b) **Union reads are materialised on demand.** A boxed union read out of a container (`Index`, `FieldGet`, sealed/boxed array field reads) is a borrowed interior pointer. If a function's first analysis leaves a class untaken and the function has such reads, the pass re-runs it once with a `CloneBox` after each read (`materialize_union_reads`). This is the lowerer's old "own a union read" step. The first, trial run is silent. A boxed union read of a mutable variable (a `CellGet`, or a `GlobalValGet` of a mutable module slot) is a view of the variable's own box, which any assignment of the variable frees, so it always gets its `CloneBox`, before the first analysis. `rc_elide` then removes the clones that nothing assigning the variable can reach (`slot_read_clobbered`), as it did for the lowerer's. Without this, `val x = g; reset(); print(x)` printed `null` after `reset` reassigned `g`.

(c) **A flat `Scalar | Null` read points into nothing.** It is not a view of its container.

(d) **`rc_exact` cell stores take the whole box.** A `MakeCell` init or `CellSet` of a boxed union takes the whole box.

(e) **`rc_exact` does not count `Copy` / `Bind` as reads.** A dead `Copy` after a shell free is no longer a use-after-release.

(f) **`rc_exact` closure captures take the whole box.** A non-`None` closure capture of a boxed union takes the whole box, as `rc_insert` consumes it. Before this, the lowerer handed the capture a `CloneBox` (RAPTOR's `create` capturing `date.weekday()`).

(g) **A materialised `Scalar | Null` clone is held flat.** After `materialize_union_reads` the pass re-runs `repr::mark_flat_nullable_fn` on the function. A `CloneBox` of a tagged `Int32 | Null` field read is then the flat `{ i1, i64 }` that the lowerer's `CloneBox` got from `repr::run`. Without this, the clone kept the read's boxed repr and `record_nullable_fields` paid a `lin_unbox_int32` call per read.

(h) **A sum read out of a record's tagged slot is fresh.** `tagged_slot_read_as` projects a sum or nullable sum out of the slot's box (`unbox_tagged_val_to_type`: a keep-packed node unwrapped and retained, a map projected into a new node, a null kept null). The result is `Def::Owned` and the record is only read (`sum_read_out_of_non_sum`). It had been left to the lowerer's `own_tagged_field_read`.

(i) **A record field store of a boxed union borrows it.** `compile_ir_field_set` stores with `SlotStore { owned: false }`: a tagged slot takes its own reference (`lin_tagged_slot_set` retains the payload), an IntLit slot unboxes, a nullable-record or sum-node slot gets a fresh projection. The caller keeps its box.

(j) **The `null` literal crosses into the null box.** A temp defined once by `Const Null` is the null pointer whatever its static type (`Cx::null_consts`), so its conversion into a boxed form (`Tree | Null` to `AnyVal`, say) is the null box, which a release ignores.

(k) **Smaller rows.** `lin_immortalize` borrows a closure-valued module `val` (it already borrowed every other kind). A conversion into `Never` (the element of `[]`) is dead code and only reads its source. A temp nothing defines (`val f = id` for a generic `id`, whose value is never materialised) is not a class. A boxed value projected into the raw `Named("T") | Null` record pointer (`NamedNullableBox`, `Fresh`) is owned, as the lowerer's `register_nr_projection` had it. `box_shell::returns_alias`'s `via_call` set follows phis and same-pointer clones of a forwarded call result.

(h)-(k) were found by the integration tests, not the gate corpus: those programs are not in it, and master only warned about them.

#723: `FreeBoxShell` of a `*SumNode` / `S | Null` value (`micro_sum_var_chain`'s `viaVar`) is a borrow. It was the "box shell" reason, the last two untaken classes in the build corpus.

**Item 9: the TCO RC heuristic is deleted.** Codegen keeps a `tco_owns` flag only for the slots in `tco_exact_slots`. At a `TailCall` it skips a pass-through parameter. For any other owned slot it releases the old value if the loop owns it, stores the new value, and sets the flag to whether the argument is in `TailCall::fresh`. At loop exit it releases an owned slot (`emit_tco_release_owned` / `emit_tco_release_exit`). The entry-pointer and new-pointer alias guards are gone, along with `tco_def`, the non-exact-slot path and the lowerer's `fresh` bookkeeping. A slot outside `tco_exact_slots` is a scalar or an immortal value, since a heap class the pass does not take is now a compile error.

The gate corpus is extended to every `benchmarks/*.lin`, the compare workloads, the RAPTOR bench entry points, each example project's `main.lin`, `docs-site/builder` and `docs-site/examples` (built with `--no-opt`), plus `docs-site/exercises/` under `lin test`. A program that fails to compile fails the gate. Over that corpus the gate counts 293902 classes, all taken (the stdlib/examples/tests/raptor part alone: the same zero).

Tests: unit `an_untaken_class_is_an_internal_compiler_error_naming_function_type_and_reason`; integration `test_formerly_untaken_shapes_are_managed_by_the_pass_alone` (replacing #708's `LIN_LOWERER_RC` comparison). The `LIN_LOWERER_RC=1` legs of the integration tests are dropped, as are the `LIN_RC_INSERT_SKIP` legs of `test_push_of_sum_node_matches_the_ownership_passs_accounting_under_asan`: a skipped function now has no RC at all, so those legs only measured the lowerer's. The `box_shell` unit tests now expect model (a): a returned parameter, copy or identity conversion is not an alias; a value forwarded by an unaudited call still is.

## ADR-127: `sortBy` keys have their own total order; object keys are a compile-time error

**Context.** `sortBy` sorts `[key, item]` pairs with `a[0] < b[0]` on boxed `AnyVal` keys, which lowers to `lin_tagged_cmp`. That function orders numbers and strings and compares any other same-kind pair by tag only, so every boolean, array or object key compared equal and `sortBy` silently returned its input unchanged. `lin_tagged_cmp` has one other job: it is what codegen calls for `<`/`<=`/`>`/`>=` when an operand is a boxed union/`AnyVal` value (`arith.rs`). The spec (§28.10) defines those operators only on numbers and strings.

**Decision.** A separate runtime comparator, `lin_tagged_sort_cmp` (`lin-runtime/src/tagged.rs`), imported by `std/array` through `import foreign "lin-runtime"` and used only by `sortBy`'s comparator. It is a total order: kinds rank `null` < boolean < number < BigInt < Decimal < string < array < object < other (all primitive numeric tags share one rank, so a `UInt64` key orders with the other numbers, not after strings by tag). Primitive numbers compare exactly: integers as `i128`, floats as `f64`, integer against float by truncation and fraction, never by rounding the integer to `f64` (so `2^53 + 1` sorts after `2^53`); NaN sorts after every other number and equals NaN. `lin_tagged_cmp` is lossy and makes NaN equal to everything, which is not a total order, so the sort comparator does not reuse it for numbers. `BigInt`/`Decimal` handles compare with `lin_bignum_cmp`/`lin_decimal_cmp` among their own kind; there is no exact cross-kind comparison in the runtime, so they rank separately rather than mixing with the primitive numbers. Strings delegate to `lin_tagged_cmp` (by byte); booleans order `false` < `true`; arrays compare lexicographically with the same comparator per element, a proper prefix first, over flat and tagged buffers alike (a sealed record array's elements are objects and are not materialised); all objects compare equal. `lin_tagged_cmp` is not changed, so `<` on boxed booleans or arrays keeps its old (unspecified) result and the new order does not leak into the operators, `min`/`max`, `minBy`/`maxBy` or the comparator-driven search functions.

The checker rejects a `sortBy` call whose key function returns a type that definitely holds an unorderable value (object, map, function, iterator, stream, promise, opaque handle, also as an array element or union member): "sortBy key must be a number, string, boolean or array; got T". A union is rejected only when none of its members is orderable, so `Int64 | Error` (a `parse` result) is accepted. The check runs for any call with both arguments present, including a trailing-comma full call. Lin has no type-parameter bounds, so this is a targeted check in `infer_call`, keyed on the env slot of the `std/array` `sortBy` import binding (like ADR-090's object-map readers), so a user function named `sortBy` or a shadowing local is unaffected. `AnyVal` and still-generic keys are accepted. Calls through an alias value (`val sb = sortBy`), a namespace import or a user generic wrapper are not checked either; these are deliberately not chased. An object reaching the comparator any of these ways compares equal (stable, no fault). `lin_tagged_sort_cmp` only reads its operands, so it is listed in `rc_insert`'s `RUNTIME_BORROWS_UNION_ARGS`.

**Consequences.** Tuple keys (`p => [p["last"], p["first"]]`) give multi-field sorts. One FFI call per comparison replaces two `lin_tagged_cmp` calls. A program that relied on `sortBy` ignoring boolean/array keys now gets them sorted.

## ADR-128: Literal types narrow on `is`, test by value, and are checked through branches

**Context.** `type StopId = "r" | "o" | "y"` and a `String` input left no type-safe way from one to the other. `c is StopId` / `match c is "r"` on a `c: String` did not narrow `c` (flow narrowing only subtracted or selected *exact* union members, and a literal is not a member of `String`). Worse, the runtime `is` test against a literal type was the bare tag check every type uses, and a literal type has no tag of its own: `"x" is StopId` and `4 is 3` were `true`, and the expression form `x is "r"` was even folded to `true` statically when `x: String`. In the other direction, a bare literal returned from a branch lost its type: `(c: String): StopId | Null => if c == "r" then "r" else null` was rejected (`String | Null`), because a string literal adopted its literal type only against a union made of nothing but string literals, and an `if` whose `else` is `null` was not checked against the expected type at all.

**Decision.**
1. *Narrowing.* A test whose type is made only of string/integer literal types (`is StopId`, `is "r"`, `is 3`, in `if`, `&&`/`||`/`!` compounds and `match` arms) narrows the place to the members of that type it can hold: a member is kept when the place type has it as an exact member, or has its base type (`String` for a string literal, and, because the narrowed binding reuses the slot, only `Int32` for an integer literal; a string literal may also come out of `AnyVal`). The matched branch/arm narrows to those members (the written type itself when all survive, keeping its alias name). The other branch/later arms subtract the exact literal members of the place type, so a literal-union scrutinee narrows to the rest (`StopId` minus `"r"` = `"o" | "y"`) while a `String` stays `String`. (`literal_test_narrowing` in `checker/expr.rs`, used by `null_test_narrowing`, `complement_narrowing` and `is_arm_narrowing`.)
2. *Runtime test.* `lower_literal_type_test` lowers `is L` where `L` has literal members to an OR of per-member tests: a literal member is the literal-pattern equality test (native compare for an unboxed scalar scrutinee, `lin_tagged_eq` otherwise), any other member the plain `is T` tag test. The expression form `x is <literal>` is no longer statically elided and goes through the same equality test.
3. *Representation at the read.* A literal union (`"r" | "o"`) is a boxed union while `String`/`Int32` are unboxed, so a slot narrowed from one to the other changes representation. A local, cell or global read of a raw `String`/`Int32` slot at a literal union (optionally with `Null`) is boxed at the read (`Coerce`, conversion `Box`, a fresh box registered owned): `literal_union_narrowing` in `lower/expr.rs`. Narrowing to a single literal (`"r"`) needs nothing: `StrLit` is a `String` at runtime.
4. *Checking literals against the expected type.* A string/integer literal checked against a union that mixes literal members with other members (`StopId | Null`) takes the matching literal type, unless the union also admits all strings / numbers (then it stays `String`/`Int32`); a non-member still fails the ordinary check. The expected type is pushed into an `if` whose `else` is `null` when it mentions a literal type, and into a callback body whose concrete expected return (seeded from the call's expected result, ADR-085) mentions one, speculatively (a failure falls back to bottom-up inference). The speculative check runs only when the body's tail can be a bare literal (a literal, an `if`/`match`, a block, `??` or array literal ending in one), and an accumulator hint (ADR-085) takes precedence, so nested callbacks are not re-checked once per level. `match` arms and block tails already received the expected type.

**Consequences.** `"roygbx".split("").map(c => match c is StopId => c else => null).compact()` is a `StopId[]`, and values that are not members go to the `else` branch at runtime. A literal test over a union of more than a few literals is a chain of string compares (no hashing); fine for the sizes literal unions have in practice. Narrowing `Int64`/`UInt8`/`AnyVal` integer places to an integer literal is not done (the literal is an `Int32` at runtime); the test still runs correctly, only the static type is not tightened. The typed IR shape is unchanged (no cache format change).

## ADR-129: Generic union parameters cancel every shared concrete member before binding

**Context.** Unifying a parameter `T | Null` with an argument `X | Null` bound `T = X` (#195), but only for `Null`: `<T>(x: T | String): T` applied to an `Int32 | String` bound `T = Int32 | String`, and so did any `T | Error`.

**Decision.** In `collect_type_subs` (checker) a pattern union's concrete members (those mentioning no type variable) that are also members of the actual union are removed from the actual before the variable members bind; with nothing shared, or nothing left, the variable binds the whole actual as before. The monomorphizer's leftover rule (`collect_subs`, lin-ir) cancels identical concrete members the same way (it previously did so only for `Null`, besides its structural score for records), so the checker and the monomorphizer agree on the binding.

**Consequences.** `T | Error`, `T | String`, and `R | Error` result seeding (`withTempFile`, ADR-085) bind the remainder. `compact`'s `(T | Null)[]` was already covered by #195.

## ADR-130: An array type in expression position, for the `fromJson` target

**Context.** `T.fromJson(v)` / `fromJson(T, v)` (ADR-031) required a bare type name, so `StopId[].fromJson(v)` did not parse ("unexpected token RBracket") and needed `type Path = StopId[]`.

**Decision.** An expression followed by an empty `[]` is never an index (an index needs a key). When the expression spells a type (an identifier, a string/integer literal, `null`, an earlier `T[]`, or `|`/`&` combinations of those, which a parenthesised `(A | B)` parses to as bitwise operators), the postfix loop reads it as `Expr::TypeRef(TypeExpr::Array(..))`. The `fromJson` special form accepts a `TypeRef` as receiver or first argument and resolves it as the target type (an unknown name is an error there rather than a deferral); anywhere else a `TypeRef` is a type error ("is an array type, not a value"). The formatter prints it with `fmt_type`, so it round-trips (`(Int32 | Null)[]` keeps its parentheses). The ADR-010 post-Dedent and line-start suppression of postfix `[` applies unchanged, and `xs[i]` / `[]` literals are untouched (the form needs `[` immediately followed by `]` after an expression).

**Consequences.** `StopId[].fromJson(v)`, `Int32[][].fromJson(v)`, `(A | B)[].fromJson(v)` and `fromJson(StopId[], v)` work without an alias. Fixed-array (`[A, B]`), generic (`Box<T>`) and bare union targets still need a `type` alias: `[A, B]` is an array literal, and re-reading any parenthesised expression in front of `.fromJson` as a type was not worth the ambiguity.

## ADR-131: A record stored in an anonymous generic record is copied; no compiler change (#372)

**Context.** `val wrap = <T>(x: T): { "v": T } => { "v": x }` with `T = P` (a sealed record) returns an unsealed boxed record: the specialised body stores the packed `P` into a string-keyed slot (a copy), and the caller, typed with the unsealed result, projects `w["v"]` back to the packed `P` (a second copy). So a write through the wrapper is not visible through the original and vice versa, unlike every other record crossing (spec §5.9.1 says records have reference semantics). The boundary fuzzer's `wrap` crossing reported it. #380 tried resealing the result after substitution and was closed: `{ "v": T }` is a deliberately open type as a parameter and a built type as a result, the type alone cannot say which, and a sealed/unsealed layout disagreement between caller and callee crashed.

**Decision.** Keep the behaviour and document it (option 4 of the #372 analysis). Storing a record into an anonymous generic record copies it and reading it back copies it again; this is the existing "widening a record copies it" rule (ADR-118, decision 3, spec §5.9.1) applied to a slot whose type is still a type parameter. Nothing changes in the checker, monomorphizer, lowerer or codegen, so no other record's representation moves. The alternatives (a provenance bit on generic function types, an explicit sealed/unsealed Coerce at call boundaries, a layout independent of `T`) each need a representation decision and a broad diff for a corner that has a one-line workaround.

**Consequences.** Documented in SPECIFICATION.md §5.9.1 and the docs-site records reference. The workaround is a concrete wrapper type (`{ "v": P }` or a named `type Box = { "v": P }` stores the same record) or treating the wrapper as a snapshot. Pinned by `test_record_stored_in_an_anonymous_generic_record_is_a_copy`; the fuzzer's `wrap` crossing stays a known divergence. If reference semantics through generic wrappers is wanted later, option 1 (a provenance bit on the callee, one shared checker/monomorphizer predicate) is the smallest sound change.

## ADR-132: `type Name = opaque` declares a nominal opaque handle type

**Context.** `std/async` and `std/event` typed their runtime handles (`threadPool`, `worker`, `emitter`) as `AnyVal`, so any value was accepted where a handle was expected (`close(42)` type-checked), handles flowed silently into `AnyVal` containers, and signatures documented nothing. The checker already has a nominal `Type::Opaque(id)` (used for `TarEntry`, `BigInt`, `Decimal`, `Regex` via a hard-coded registry) that never widens to or from `AnyVal`, but there was no way for a stdlib `.lin` file to declare one.

**Decision.** The declaration form `type Name = opaque` (the body is the reserved word `opaque`) resolves to `Type::Opaque(decl_id(name, module))`, so identity is the declaring module plus name. It is accepted only when type-checking the trusted stdlib (the same gate as `lin_*` intrinsics, ADR-060); user code gets "`opaque` types can only be declared by the standard library", and a parameterised `opaque` declaration is rejected. `std/async` declares `ThreadPool` and `Worker`; `std/event` exports `type Emitter = Worker` (an alias, since an emitter is a worker). The `lin_thread_pool`/`lin_worker`/`lin_request`/... intrinsics are generic over the handle type, so no codegen or runtime change is needed: an opaque handle has the same representation as before.

**Consequences.** Passing a non-handle (or an `AnyVal`) where a `Worker`/`ThreadPool`/`Emitter` is expected is a compile error, and a handle no longer widens to `AnyVal`. User-visible signature changes: `threadPool`, `worker`, `emitter` return `ThreadPool`/`Worker`/`Emitter`; `poolAsync`, `request`, `message`, `close`, and event `send`/`request`/`drain`/`stop` take them. Code that annotated a handle as `AnyVal` must name the new type (in-tree: `examples/event-transfers`, `stdlib/event.test.lin`). The kind generalises to later handle types (e.g. the process handle, currently an `Int64` alias) without further checker work.

## ADR-137: Parameterised opaque handle types (`type Worker<Msg, Reply> = opaque`)

**Context.** ADR-132's opaque handles carried no type information, so `worker`/`request`/`message` still took and returned `AnyVal`: a handler's message and reply types were forgotten at the handle, and `request(w, 5)` against a `String` worker type-checked. `Promise<T>`/`Shared<T>` already carry a payload type, but only as built-in compiler variants.

**Decision.** `type Name<A, B> = opaque` is allowed in the trusted stdlib. `Type::Opaque` became `Opaque(id, args)`; each declared parameter is stored as a `Named(param)` argument in the declaration body, so the ordinary generic-alias `substitute` replaces them at each use-site. Arguments are checked nominally and INVARIANTLY: two handles are compatible only when they have the same declaration id and each argument pair is compatible in both directions (a handle both receives `Msg` and yields `Reply`, so neither direction of widening is sound). TypeVar arguments unify as usual, so `request<Msg, Reply>(w: Worker<Msg, Reply>, msg: Msg): Reply | Error` infers both from the handle. The walkers that already recursed into `Promise<T>` (zonking, substitution, monomorphisation and mangling, `contains_type_var`, erasure, `collect_type_subs`) recurse into the arguments; the runtime representation is unchanged (the arguments are static only). A bare `Worker` (no arguments) is an ERROR ("Type 'Worker' requires 2 type argument(s)"), exactly like any other generic alias: defaulting to `AnyVal` arguments would not interoperate under invariance and would reintroduce the untyped escape hatch. In an `is` test the arguments are omitted (`x is Worker`; the grammar has no generic type in a pattern): it checks only the handle kind at runtime and takes the arguments from the scrutinee's matching union member. The cache format version was bumped (the bincode layout of `Type::Opaque` changed).

**Consequences.** `std/async`: `worker<Msg, Reply>(handler: (Msg) => Reply, ...): Worker<Msg, Reply>`, `request(w, msg): Reply | Error` (the `Error` is the one injected at the worker boundary on a handler fault, formerly hidden inside `AnyVal`), `message`, `close`. `std/event`: `Emitter<T, S>` is `Worker<Msg<T>, S>`, so `send`/`request`/`drain`/`stop` check the payload against the emitter. User-visible: annotations spelling `Worker` or `Emitter` need arguments, and code that sent the wrong message type to a worker is now rejected. `ThreadPool` stays non-parameterised. User code still cannot declare opaque types. A handler with an unannotated parameter infers `Msg` and `Reply` from an annotated binding (`val w: Worker<Int32, Int32> = worker(n => n * 2, ...)`, through the expected-result seeding every generic call gets). With neither a parameter nor a binding annotation (`val w = worker(n => n * 2, ...)`) `Msg` cannot be inferred, and the `worker(...)` call itself is rejected with a message suggesting both forms (rather than a later `request` reporting "cannot infer a concrete type").

`is Worker` in a pattern or an `if` condition omits the arguments and takes them from the scrutinee's single matching union member (an alias such as `type W1<T> = Worker<T, T>` fills the opaque's own argument count). When the scrutinee holds two instantiations of the same handle (`Worker<String, String> | Worker<Int32, Int32>`), the runtime test cannot tell them apart, so narrowing to either would be unsound: the `is` test is rejected with an error naming both. A value whose type is or includes a type variable (`<T>(x: T | Worker<Int32, Int32>)`, a bare `T`, an unannotated lambda parameter) is ambiguous the same way, because `T` may be specialised to a Worker with other arguments and the monomorphizer does not re-check the narrowing; a bare `is Worker` on it is rejected too. (`AnyVal` is not such a member: a handle never converts to `AnyVal`, ADR-132. With no Worker member and no type variable, the test can never succeed, so the `Worker<AnyVal, ...>` placeholder narrowing is dead code.) A guard-free `is Worker` arm also removes the Worker member from later arms. Specialisation names mangle a parameterised opaque by its full declaration id as `Opq<name length>_<name>_<hex module tag>_<args>`, which decodes one way only, so same-named handles from different modules cannot collide.

## ADR-133: A bare `AnyVal` argument binds a generic param's type parameters to `AnyVal`

**Context.** The AnyVal survey listed "bare `AnyVal` into a generic `<T>` leaves `T` unresolved at monomorphization" as a blocker for the `array.lin` boxed internals. Probing the current compiler showed the common shapes already worked: `T`, `T[]`, `Iterator<T>`, `T | Null` and `T | Error` all bind `T` to the `AnyVal` wildcard (checker `collect_type_subs` and monomorphizer `collect_subs`, "Gap 1"), and the sound rejections are already clear (`AnyVal` to a record or `{ String: T }` param is "Argument 1 has type AnyVal, expected ..." because that needs `fromJson`, ADR-045 / `requires_structured_decode`; `Stream`/`Shared`/`Promise` never widen to `AnyVal`). The remaining hole was a tuple param `[String, T]` (and, before #474, a function param `(T) => U` / `() => T`). A bare `AnyVal` argument there left `T` unbound and failed "cannot infer a concrete type for the type parameter(s) of generic function ..." even though the call type-checked.

**Decision.** Bind, do not diagnose. When the actual argument type is the `AnyVal` wildcard and the pattern is a `FixedArray`, every type parameter inside the pattern binds to `AnyVal`, in a separate LAST pass, `weak_anyval_bind`, that the checker's call inference and the monomorphizer both run after every other argument has been unified. It runs after the per-argument merge and the expected-result seeding of ADR-135 (in both passes), only fills type parameters that are still unbound and never overrides a binding, so a concrete sibling argument that pins `T` wins in both passes whatever the argument order (the checker keeps the last binding and the monomorphizer the first, so an arm that bound during per-argument unification made the two disagree and silently corrupted `twiceT(5, anyvalTuple)`; the call is now rejected as before). The call then monomorphizes at the tagged `AnyVal` representation, which matches the boxed argument. Binding is sound here because the argument is already dynamic; nothing narrower is known and nothing narrower is claimed. A type parameter that no argument pins (`mk = <T>(): T`) still reports "cannot infer".

**Callable params are not handled (after #474).** The first version of this ADR also bound `(T) => U` / `() => T` params to a bare `AnyVal` function. #474 made a function unable to widen to `AnyVal`, so a bare `AnyVal` can no longer hold a callable and that shape is unreachable from user code. The `Function` arm of `weak_anyval_bind` and its tests were removed; only the tuple binding, which a parsed JSON array or an `AnyVal` array literal still reaches, remains.

**Consequences.** `array.lin` no longer carries an `AnyVal`-only copy of the merge sort (`_sortJ`; `sortBy` calls the generic `sort` on its pair array) or the unused `_mapJ`/`_filterJ` wrappers, and `dedupBy`'s run key is `K | Null` instead of `AnyVal`. `_reduceJ` and `_keyedPairs` stay: they are the intentional heterogeneous-accumulator fold (mixed numeric widening) and the `lin_map` pair builder, not binding workarounds. Pinned by `test_bare_anyval_binds_generic_params` and the two `test_bare_anyval_tuple_*` rejection tests.

## ADR-136: `parallel` is typed `<T>((Promise<T> | (() => T))[]) -> (T | Error)[]`; `parallel` and std/event no longer rely on the Function-to-AnyVal exemption (#477)

**Context.** `std/async.parallel` took `AnyVal` and returned `AnyVal[]` because the argument may mix thunks and already-spawned promises, and the checker's Function-to-AnyVal rule (#468, #473) was waived for stdlib callees (`callee_is_stdlib_import`) and trusted-stdlib code (`lenient_json`) to let it through. Retyping the parameter to a real function-array type panicked with a misaligned pointer: the `Parallel` intrinsic codegen unconditionally unboxed its argument as an `AnyVal` box, but a typed `(() => T)[]` arrives as a bare `LinArray*`, so it read the array's `len` field as a pointer.

**Decision.** (1) Codegen unboxes the `Parallel` argument only when it is not statically an `Array` (the same rule `Race` already follows). (2) The parameter is `(Promise<T> | (() => T))[]`: an array with a union element is already the tagged layout (`elem_tag` 0xFF with `TAG_FUNCTION`/`TAG_PROMISE` elements) the runtime dispatches on, so thunk-only, promise-only and mixed arrays all work. (3) The result is `(T | Error)[]`, not `T[]`: the runtime returns a tagged array, so a `T[]` with scalar `T` would be read as a flat scalar array (silent corruption: `parallel([() => 1, () => 2, () => 3])` summed to the wrong value), and a faulted task already yields an `Error` in its slot, so the union is also the honest type. (4) `parallel` and std/event no longer need the exemptions, and `std/event` uses the `lin_length` intrinsic directly. The exemptions themselves stay, but only for a NAMED allowlist of the stdlib's pure observers of an `AnyVal` (`std/array.length`, `std/string.toString`, `std/io.print`/`printErr`, `std/object.isEmpty`/`isError`/`isOk`/`isNull`): removing them made `length(rowsWithAClosureField)` and `toString(recordWithAClosureField)` compile errors (the boundary fuzz and `test_array_element_field_write_every_field_class_326` hit it). The list is deliberately explicit rather than "any `std/` callee": a std function that returns or forwards its `AnyVal` argument (`unwrapOr`, `request`/`message`, `jq`, `fromJson`) would let a closure be called back with unchecked arguments or sent to another thread, so those reject a function-containing argument like any user sink. (5) An `AnyVal[]`/`AnyVal` passed to `parallel` is now a type error (the parameter is a typed thunk/promise array); build the array with its element type, or annotate it.

**Consequences.** User-visible: `parallel` returns `(T | Error)[]` (callers match on `Error` before using an element; in-tree `examples/processes` and the parallel benchmarks were updated) and accepts a typed thunk array. A function-containing value still reaches an `AnyVal` parameter only through the named std observers above (never a user-defined sink or a forwarding std function).

## ADR-135: The monomorphizer merges argument bindings with the checker's precedence (#476)

**Context.** `twoP(1, e)` with `twoP = <T>(a: T, b: T)` and `e: Int32 | Error` printed `1|2228288`; `twoP(1, 2.5)` printed `1|2`; `pair(1, 2.5)` returned `[1, 2]`. The checker binds `T` from the first argument and, for a later argument, keeps that binding only when the new argument is assignable to it, otherwise takes the later (wider) type (`collect_and_save_subs_no_clobber`, plus `union_contains` widening inside one argument). So the call's typed result and arguments used `T = Int32 | Error` / `Float64`. The monomorphizer's `collect_subs` was first-wins (except a `T` to `T | Null` widening), so it specialised `twoP$Int32` and read the boxed union / `Float64` argument as a raw `Int32`. Same family as the AnyVal precedence mismatch of ADR-133.

**Decision.** One precedence rule, implemented ONCE in `lin_check::compat` and called by both passes (so they cannot drift): `rebind_type_var` (within one unification the later candidate wins, except `T | Null` is never narrowed back to `T`) and `keep_established_binding` (across arguments an established binding survives a later candidate that is assignable to it, via `arg_compatible_env`, or that omits a required record field of it; otherwise the later candidate replaces it, last wins). The checker's `collect_type_subs` / `collect_and_save_subs_no_clobber` and the monomorphizer's `collect_subs` / `merge_arg_subs` all call them. The compatibility test is evaluated against a real type env (`TypedModule.decls` of the module and its imports, rebuilt in the monomorphizer) and the module's `lenient_json` flag (`TypedModule.lenient_json`), exactly as the checker evaluates it, so recursive aliases (`type L = { "next": L | Null }`) compare structurally instead of every `Named` being vacuously compatible. The expected-result seeding (`collect_subs(ret_type, result_type)`) runs after the arguments, so a result type can never widen `T`. `instantiate_generic_value_args` (ADR-134) merges with the same function. The checker does not always reject a conflicting pair (it takes the later type, e.g. `pattern.rs` `collect_and_save_subs_no_clobber`, or an `Iterator` against an array), so the monomorphizer does the same rather than assuming such calls were rejected.

Because a record literal bound for a generic parameter is typed bottom-up before a LATER argument can widen `T`, a non-empty record-literal argument whose type differs from the settled concrete parameter type is re-checked against it (`retype_degenerate_empty_literal_args`), so `twoP({ "v": 1, "next": null }, l)` builds the literal at `L`'s layout instead of passing a differently laid-out record.

**Consequences.** `twoP(1, e)` specialises at `Int32 | Error`, `twoP(1, 2.5)` and `pair(1, 2.5)` at `Float64` (`1.0|2.5`, `[1.0, 2.5]`), `rec2({ "x": 1, "y": 2.5 })` at `Float64`, `apply2(1, 2.5, show)` / `map2(1, 2.5, half)` agree with the checker, and the recursive-alias case keeps the alias; the narrower-after-wider order is unchanged. Pinned by `test_generic_later_wider_argument_widens_t_consistently` and `test_generic_bindings_agree_across_function_args_recursive_aliases_and_one_argument`.

## ADR-134: A generic function named as a call argument is instantiated at the use site

**Context.** The AnyVal survey listed "a generic function cannot be used as a first-class value" as a blocker: `isError`/`isOk`/`isNull` had to stay `(x: AnyVal)` because `xs.filter(isError)` did not work with a generic `<T>(x: T)`. Probing showed it was worse than a missing feature. A bare generic name reaching a combinator (`filter(xs, isBig)`, `map(xs, id)`) was eta-expanded by `eta_expand_named_arg` into `(p: T) => isBig(p)` over the generic's OWN unbound type parameter, which then specialised at no concrete type: `filter(xs, isBig)` returned `[]` and `map(xs, id)` returned `[null, null, null]` with no diagnostic. Other uses (`takes(isBig)`, `val f: (Int32) => Boolean = isBig`) hit the "used as a first-class value, which is not supported" error.

**Decision.** Instantiate at the use site, or report the existing error. When a call argument is a bare reference to a generic function (or an alias of one), the monomorphizer computes the EXPECTED function type of that parameter: for a generic callee, the callee's parameter type with the type parameters pinned by the other arguments (and the expected result) substituted; for a non-generic callee, its declared parameter type. If the expected parameter types are concrete and at least as many as the generic's own parameters, the argument is rewritten to the lambda `(p0, ..) => g(p0, ..)` over those types and the inner call is specialised by the usual call rewrite (so `isBig` becomes `isBig$Int32`). Otherwise the argument is left alone and the "first-class value" diagnostic reports it, as before (no miscompile path remains). Callbacks with more parameters than the generic (`for`'s `(T, Int32) => U` given a one-parameter generic) work; fewer is rejected. Binding a generic function to an annotated `val` (`val f: (Int32) => Boolean = isBig`, no call to anchor the expected type) also stays the diagnostic: that is out of scope for the minimal fix. (A NON-generic function bound the same way, e.g. `val check: (AnyVal) => Boolean = isError`, was never affected and still works.)

**Consequences.** No miscompile path remains for a generic named as a call argument: it is either instantiated at a concrete type or reported. The stdlib predicates `isError`/`isOk`/`isNull` stay `(x: AnyVal)` deliberately: retyping them `<T>` would turn their other first-class uses (`xs.filter(isError)` inside a generic body, `val p = isError`, `if b then isError else isOk`, `[isNull, isError]`) into this diagnostic, so the instantiation fix unblocks callers but does not justify that signature change. The pass runs before the combinator inlining, so a named generic callback still takes the inline-intrinsic path once it is a lambda. Pinned by `test_generic_function_passed_by_name_is_instantiated_at_the_use_site` and `test_generic_function_value_with_no_concrete_expected_type_is_a_clear_error`.

**Addendum (contexts beyond call arguments).** The same instantiation applies wherever the context fixes the function type: an annotated `val`/`var`, the branches of an `if`, the tail of a block and the elements of an array literal under that annotation (or as a call argument whose parameter type is concrete). A bare generic function in an array literal element or `if` branch that is *inferred* (no annotation or expected function type around it) is reported by `lin check` itself, with an annotation hint, so `check` and `build` agree (`Checker::reject_unpinned_generic_value`; a surrounding expected type that mentions a function type disables it). Pinned by `test_generic_function_value_is_instantiated_at_the_annotated_context` and `test_generic_function_value_without_a_fixed_type_is_a_check_error`.

## ADR-138: An open record type cannot fill a missing optional field (#492)

**Context.** Record compatibility allowed a value to omit any target field whose type includes `Null`. Combined with width subtyping that was unsound: `val e: {} = { "a": "hello" }` widens a record that has `"a": String` to `{}`, and `{}` was then accepted as `{ "a": Int32 | Null }`, so `f(e)` read the String as an Int32 (garbage). The same hole went through any anonymous-record parameter (`(m: { "b": Int32 }) => f(m)`), and it made `Worker<{ "a": Int32 | Null }, R>` and `Worker<{}, R>` interchangeable under ADR-137's invariance.

**Decision.** A missing field is filled with `Null` only from an EXACT value, one known to carry no field beyond its type's:
- a **packed sealed** record (ADR-057: a named record type, or an anonymous record type whose fields are all slot kinds, such as a literal-typed `val`), which is a packed struct holding exactly its type's fields; a wider value is projected into it, so the extra field is gone. "Packed" is decided by `Type::sealed_fields`, the predicate codegen packs by, not by the `sealed` flag alone: an empty named record (`type E = {}`) resolves sealed but has no struct to project into, so it stays a boxed object that may carry extra fields and is not exact;
- a **record literal** without a `...spread` at the point it is checked (`f({})`, `f({ "b": 1 })`, a default `opts: T = {}`, `val p: T = { ... }`, an overloaded call's argument), whose fields are all visible. A spreading literal copies an arbitrary value's fields, so it is not exact. Only the literal itself is exact: a non-literal value in one of its fields, or a map value, is checked as usual.

An open record type (an unsealed one: an anonymous-record parameter annotation, which stays open for layout sharing per D3a; `{}`; a record with `AnyVal`/function fields) may be a widened view and is rejected. An `AnyVal` value (a decoded value, a destructuring `...rest`) likewise no longer converts implicitly to a record with an optional field of a concrete type: that is a structured decode target now (`requires_structured_decode`), unless every such field is itself `AnyVal`/`Null`; the mismatch explanation suggests `T.fromJson(v)` or `match v is T`.

The rule lives in the Object arm of `compat::is_compatible_env`. Literal exactness is an explicit parameter of the internal `compat_impl`, entered through `compat::is_compatible_record_literal`: it survives only the unfolding of the TARGET (a `Named` alias, a union's members) and is dropped for every nested value, so it cannot leak into fields or map values. `check_expr`, call-argument checking (`fresh_arg_compatible`) and overload selection (`select_overload`) use it for a spread-free `Expr::Object`. The mismatch explanation says the source is an open record type and suggests copying it into a record literal built from the fields the value has (`{ "b": v["b"] }`), a named-type value, or adding the field to the source's type. We considered a runtime field check at the boundary, which would cost a copy or a tag test on every such conversion, and rejecting every missing field, which would break the optional-field options-record pattern; the exactness rule keeps both literal and named-record callers working.

**Consequences.** `val e: {} = { "a": "hello" }; f(e)` and the parameter re-pass are compile errors. In-tree code (stdlib, examples, the integration suite, RAPTOR, and the pending #496 `HttpOptions` with `"headers": { String: String } | {} | Null`) needed no change: options records are passed as literals, literal-typed `val`s, or named records. Code that forwards an open-record parameter into a type with extra optional fields must now name the source type, add the field, or rebuild the record as a literal. No lowering or codegen change.

## ADR-139: A `lin-runtime` FFI decl returning a sealed record is passed the record's descriptors

**Context.** A sealed record is a packed struct whose layout only codegen knows (`sealed_field_layout`: declaration order, natural alignment, 16-byte tagged slots, the 24-byte header). The runtime built every record-shaped FFI result (regex `Match`, fs `FileStat`, http `Response`, …) as a `LinMap`, so those decls were typed `=> AnyVal` and each stdlib wrapper either let the AnyVal→record projection convert it or rebuilt the record field by field (`stat`/`lstat`). Typing the decl as the record directly is not possible on its own: ADR-088 forbids a `TAG_MAP` standing in for a record, and the runtime cannot recompute codegen's layout without duplicating it (the json layout copy shows how such duplicates drift).

**Decision.** The caller passes the layout. A call to an `import foreign "lin-runtime"` decl whose DECLARED RETURN TYPE carries a sealed record gets two hidden trailing arguments, `(…declared args, named_desc, heap_desc)`: the same static descriptor globals codegen emits for that record's own allocations. The rule is decided from the return type alone (`lin-ir` `lower/runtime_ffi.rs::record_return_target`): exactly the shapes `R`, `R[]`, `R | Null`, `R | Error` and `R | Null | Error` qualify, where `R` is a sealed record; any other shape takes no hidden args. It is applied in one place in lowering: the `ForeignImport` statement records the slot (only for the reserved `lin-runtime` path, so user FFI keeps its C-type validation), and the imported-call path appends the args (`Intrinsic::SealedDesc`, the descriptor address as an `Int64`). The runtime packs its field values straight into the struct with `sealed::record_from_fields` (no intermediate map; the same per-kind conversion as a map-sourced pack) and returns the representation codegen already uses for the declared type: the raw struct for `R` or `R | Null`, a 0xFD pointer-backed array (`record_array_from_fields`) for `R[]`, and a `TAG_RECORD` box (or the error map) for `R | Error`.

**Consequences.** `regex.find`/`findAll` (`Match | Null`, `Match[]`) and `fs.stat`/`lstat` (`FileStat | Error`) return typed records with no AnyVal projection, and `stat`/`lstat` no longer copy every field. Because the struct carries the caller's own descriptor pointer, narrowing and projection take the pointer-equal fast path. The Lin record and the Rust builder are written separately, so three guards keep them in step. `record_from_fields` faults with the field name when the runtime does not fill exactly the record's fields with compatible tags (a numeric field takes any numeric tag, every other kind its own), so a rename on either side fails at the first call instead of storing a silent null; the check is one descriptor walk, kept in release builds. `lin_common::tags::RUNTIME_RECORD_FFI` lists every converted decl with its declared arity: lin-runtime's `runtime_record_ffi!` asserts each symbol's real signature (the declared args plus two `*const u8`) at compile time against it, and lowering rejects a `lin-runtime` decl whose record return and the list disagree. A converted decl reached other than by a direct, complete call (a value reference, a combinator callback, a partial application) would lose the hidden args, so lowering reports it as an error. Packing directly is cheaper than the old path, which built a map and then projected it. The same mechanism covers http `fetch`/`fetchWith` (`HttpResponse | Error`), url `parse` (`Url | Error`), `udpRecvFrom`/`tcpAccept` (`Datagram`/`TcpPeer | Null | Error`), `exec`/`shell` (`ExecResult | Error`) and `memInfo` (`MemInfo | Error`), whose wrappers no longer copy the record field by field; `sealed::fv` holds the field-value constructors. Pinned by `test_runtime_built_sealed_records` and `test_runtime_built_sealed_records_net_process_http` (output plus leak-count checks), the `runtime_ffi` lowering unit test, and the `runtime_record_ffi` runtime unit tests (signature list, field drift).

## ADR-140: A recursive record is re-projected deeply, cycle-safely, and shares where layouts agree (#501)

**Context.** A raw nullable record (`Node | Null`, a packed pointer or null) converted to another nullable-record type whose layout differs used to be re-projected one level: the head was copied into the target layout and its `next` pointer was carried over, still in the source layout, so walking the result read the wrong offsets (#501). The fix had three constraints: no walk when the layouts already agree, no unbounded recursion on a long list, and termination on a cyclic value, which the checker allows (`var a: NodeR = ...; a["next"] = a`).

**Decision.** Codegen emits one helper per layout pair (`__lin_nrrp_<hash>`). For a non-recursive pair the helper copies by offset. For a recursive pair (a field type mentions a `Named` record) it calls a worker `__lin_nrrpw_<hash>(src, map)` with a fresh source-to-copy pointer map (`lin_ptrmap_new`/`get`/`insert`/`free` in `lin-runtime`). The worker copies one record with its nested re-projected record fields left null, enters the copy in the map, then fills those fields: the first field of the same layout pair (the tail, `next`) by looping, and any other one (`l`/`r` of a tree, or a mutually recursive record) by calling the worker of its own pair with the same map. A source record already in the map is not copied again; the field gets another reference to its copy. Whether a field needs a copy at all is the coinductive `deep_same_layout` test: a nested record whose layout matches all the way down keeps its pointer. The top-level decision stays the shallow `Type::same_layout`, because the IR conversion table uses it to decide that the result is a fresh +1.

**Consequences.** Spec §5.9.1 states the user-visible rule: the copy reaches every record whose layout differs and shares from where the layouts agree, so a value can be partly shared (a `Node2` converted to `Node` copies the head and shares the chain, so `c["next"]["v"] = 9` is visible through the original). A cycle in the source is the same cycle in the copy; like the source cycle, it is not reclaimed by reference counting. The map costs one hash insert per copied record and is only built for recursive types. Only the tail field is a loop, so a tree as deep as a long list along a non-tail field can still exhaust the stack. Pinned by `test_reordered_recursive_nullable_record_is_reprojected_deeply`, `test_identically_laid_out_recursive_record_is_not_deep_reprojected`, `test_cyclic_recursive_record_reprojection_preserves_the_cycle` and `test_million_node_reordered_list_reprojects_without_stack_overflow`.

## ADR-141: Rigid type parameters in a generic body, backed by a post-monomorphization verifier (#508)

**Context.** The checker treated every `TypeVar` as compatible with every type, so inside `<T>(x: T): Int32 => f(x)` the call `f(x)` type-checked for any `f`, and the generic body was never re-checked per instantiation. Monomorphization then specialised it for whatever the caller passed: `g(v)` with `v: { "a": String }` into `f: ({ "a": Int32 | Null }) => Int32` printed a garbage integer, `<T>(x: T): Int32 => x` failed in LLVM ("Call parameter type does not match function signature"), and `<T>(x: T) => x + 1` panicked in codegen. Two fixes were possible: (a) re-check each specialisation after substitution, reporting at the instantiating call (C++-template-like), or (b) reject the misuse in the generic body itself. A first version did only (b), and review found it incomplete: every place the checker treats a `TypeVar` permissively (untyped lambda parameters, targets that merely mention a type variable, the `Promise`/`Stream`/`Shared` compat arms, operators, calls, `Number`) is a potential hole, and closing them all in the checker cannot be done cheaply or provably.

**Decision.** Both. (b) gives early, precise errors at the definition (also in `lin check` and the LSP); (a) is the soundness backstop at build time.

*The rigid rule.* While a generic function's body and declared return are checked, its own type parameters are *rigid*: a thread-local stack in `compat.rs`, pushed by an RAII `RigidTypeParams` guard from `infer_function`/`infer_function_with_hints`, so every exit path pops it. Two `compat` arms, ahead of every structural arm, decide any pair involving a rigid id:
- a rigid `T` value fits only the same `T`, a non-rigid inference variable, or a union with such a member, so `T` into `T[]`, into another parameter `U`, or into a concrete type is rejected;
- a value fits a rigid `T` only when it is that `T`, a non-rigid variable, `Never`, or `Null` under lenient JSON, so a concrete value (including a parameter default such as `y: T = 1`) cannot stand in for `T`.

The ops rules reject every operator on an unbounded rigid operand except `==`/`!=` and ordering between two values of the same `T` (stdlib `sort` needs `<` on its element type). Calling a `T` is also rejected. A `Number` parameter is deliberately *not* rigid: ADR-096 makes `Number` into a concrete integer target a designed widening (`(x: Number, y: Number): Int64 => x - y`), so the instantiations where that goes wrong (`(x: Number): Int32 => x` at `Float64`) are the verifier's to catch. An untyped lambda parameter whose hint is a rigid `T` takes the hint, so `xs.map(x => f(x))` is checked against `T`. A callee's own unbound `Number` var is not such a hint: `apply(3, y => y * 2)` with `g: (Number) => Number` leaves `y` free for the call to bind, as before. **Literals in `Number` bodies are typed as before.** This decision does not change literal typing: `if n > 0 then n else 300` is still `Int32` in the generic body, and `acc + 1` still widens as it did. The verifier therefore skips a numeric mismatch that comes only from an unsuffixed integer literal: an `if`/`match` branch whose result type a sibling literal branch chose (an integer or float literal; `mono_verify::literal_typed`), and an integer value whose type a literal chose (the literal itself, or a branch, block tail, negation, conversion or arithmetic over one; `mono_verify::int_literal_typed`). Those programs keep their previous meaning. Where that differs from the equivalent concrete program (at `Int64`, `if n > 0 then n else 300` truncates the `n` branch to `Int32`), it is a literal-typing question for a follow-up, not a #508 violation. `crates/lin/tests/generic_concrete_gate.rs` pins this. It builds 74 `Number` shapes at 8 instantiation types, plus 13 fixed programs (compositions through `var`, closures, `map`, records, arrays, imports, chains and main-module bindings). Each row's output must equal the output recorded from the previous compiler (`generic_concrete_gate.expected`). The only exceptions are the listed #508 holes, tightenings where the concrete program is rejected too, and fixes that print the concrete program's value. Relatedly, a `Number` function's *concretely declared* numeric return is no longer re-synced to its body's type after substitution (the ADR-014 re-sync is for a return that was itself a type variable): `(x: Number): Float64 => x` at `Int32` used to return an `Int32`, and the call site re-derived the result of `(x: Number, y: Number): Int32 => x - y` from the un-widened body, so `print(d(one, five))` printed `4294967292` where `val r = d(one, five)` held `-4`. Both now follow the declared type. A parameter default that pins a type parameter no other parameter mentions (`default: D = null`) suspends that one id while its default is checked.

Generic ids are module-unique: `Checker::set_module_tag_avoiding` gives each module its own 65536-id range, so an imported generic's leftover parameter (`E` of `ok`) can never be mistaken for the importer's own rigid parameter that happened to get the same number. The range is picked from a hash of the module tag, and on a collision with a range the module must avoid (those of its transitive imports, recorded as `TypedModule.generic_tv_base`, plus its import-cycle peers', assigned in tag order) the next free one is taken. The choice depends only on the tag and those ranges. The module's cache key covers its direct imports' signatures, and each of those embeds its own ids, so a change of range anywhere below normally changes the key too; the key does not list the transitive import set itself, so in theory a transitive import could move to a different range without changing any direct import's signature, leaving a cached module whose range now overlaps it. That would only make one leftover parameter look rigid (a spurious, cache-clearable error), and we have not seen it happen. Bucket 0 (from 9001) is reserved for the checker's hard-coded intrinsic ids, and the top range ends below the `AnyVal` wildcard `u32::MAX`. Outside its own body a type parameter is not rigid: a callee's leftover parameter at a call, and a generic function passed by name where a concrete function type is expected (ADR-134), keep the permissive rule. A DIRECT SELF-RECURSIVE call is treated the same way, because polymorphic recursion re-instantiates the function's own parameters (`<T>(x: T, n)` calling `d(if n > 2 then x else null, …)` at `T | Null`, or `nest([x], …)` at `T[]`): the callee's `T` is a slot to bind, not a concrete target, so the ids it quantifies are suspended for that call's argument-compatibility checks only — the arguments themselves were already checked, so a rigid misuse inside one (`f(takesInt(x), …)`) is still reported. Diagnostics name the parameter (`` `T` ``, not `?T9001`), write operators as symbols, and suggest a generic target, a `Number` bound or a concrete parameter.

*The verifier.* `lin-ir/src/mono_verify.rs` runs on every native specialisation right after its body is substituted. It re-validates the points where a concrete mismatch becomes a representation mismatch: call arguments against the callee's parameter types (a callee still generic at that point, such as an imported generic called through its boxed symbol, is checked at the bindings its concrete arguments imply) and a call of a non-function; the body against the declared return, including a concrete numeric return that substitution re-synced to the body's type (ADR-014); annotated `val`/`var`, reassignment, and array/record literal entries; `if`/`match` branches against the result type; arithmetic, bitwise, `!`/`~` operands, `if` conditions and orderings, but only at sites whose operand was a type variable before substitution (an operator the checker typed between concrete operands passed its own rules, which are looser than the verifier's: `+` on strings, a truthy `if` condition, `&&`/`||` on any operand, and must stay accepted; `&&`/`||` are never checked); and numeric `Coerce`s. Only fully concrete pairs are checked, so dynamic (`AnyVal`) code is never second-guessed. A number flowing into a different number type is accepted only when it is one of spec §21's lossless widenings (`compat::is_numeric_compatible`, the rule non-generic code is checked by), so implicit narrowing is a compile error in instantiated `Number` code exactly as in concrete code: `(x: Number): Int32 => x` at `Int64`, `(x: Number): UInt8 => x` at `Int32`, a `UInt64` from an `Int32`, a `UInt64` into an `Int64`, a `Float64` into a `Float32`, and an `Int64` `x` passed on to an `Int32` parameter are all rejected, with a help naming the explicit cast (`toInt32(...)`). An integer literal whose value fits the slot is accepted. Before this, an integer into a narrower integer silently truncated at some use sites and not others (`print(f(big))` showed the untruncated value while `val r: Int32 = f(big)` held the low 32 bits); the decision (#525 review) is that §21 holds for every instantiation. ADR-096's "arithmetic at operand width wraps" is unchanged: only the flow of a value into a narrower slot is checked. Orderings (`<`, `<=`, `>`, `>=`) are checked too: the checker allows ordering two values of the same `T` (for `sort`/`min`), so an instantiation at a type with no ordering (spec §28.10: anything but numbers and strings; a union is accepted when some member is ordered) is an error instead of a meaningless comparison. Calls between the generics of an imported module are specialised too: re-homing an imported generic's body into the importer turns a call to a sibling generic export (`g`'s `f(x)` when both come from one module) into a cross-module generic call, so `f`'s body is substituted and verified at the instantiation instead of running the boxed original unchecked (which printed `0` for `g(2.5)`). A violation is a type error at the outermost instantiating call, naming the specialisations outermost first (`` `h` with type arguments [Float64], which instantiates `g` … ``), reported once per call, with a `here:` note at the offending expression when the generic is defined in this module. Before verifying, `prune_dead_type_arms` drops `is K` match arms that are impossible for the concrete scrutinee (`is Int32` at `T = String`), which used to be compiled at the wrong type and panic in `arith.rs`.

Cost: over the 33 `benchmarks/*.lin` programs plus RAPTOR's `bench.lin` (debug `lin`, `LIN_NO_OPT=1`), the verifier took 0.56 ms in total, 0.8% of monomorphization time and under 0.001% of build time (RAPTOR: 0.27 ms of a 3.8 s build).

**What is guaranteed.** A program that `lin build` accepts never contains a specialisation that fails the verifier's checks above; this is the soundness claim, and it holds at build time, not in `lin check`. The rigid rule is a best-effort early report of the same errors. Indexing, field access, destructuring and spreading (`{ ...x }`, `[...xs]`) on a `T` stay dynamic (like `AnyVal`): `x["a"]` on a `T` that is not a record yields `null` rather than an error, and a spread copies whatever entries the instantiated value has. Diagnostics never show internal type-variable ids: `Checker::check_module` renders every `?T<id>` in its diagnostics as the type parameter's declared name (a thread-local id-to-name registry filled as generic bodies are checked) or `_` for an unsolved inference variable.

**Consequences.** User-visible tightening: a generic body that relied on `T` being treated as whatever the call passed is now a compile error. Measured over all `.lin` files in stdlib, examples, benchmarks (incl. RAPTOR) and the integration fixtures, the in-tree fixes were: `<T>(a: T, b: T): T => a + b` in `examples/generic-fn-by-name/main.lin` and one inline integration test (now `Number`); `err(r["error"])` after a narrowing match in `examples/processes/outcome.lin`, its `mono_pattern_slots` copy and two inline tests (the `else` arm's `r["error"]` is `E | Null`, now bound by a `has` arm); `std/object`'s `get`, rewritten so its result is `T`, not `T | Null`; and nine inline integration-test programs whose generic bodies did the same things (a re-index after a null check returned as `T`, `x + 1` on a map key `K`, a `Result<T, E>` returned as `Result<U, E>`, a concrete literal returned as `T`), rewritten to keep testing their original subject. Every one of those really was unsound for some instantiation. A bounded type-parameter syntax beyond `Number` does not exist yet, so "the body only needs `T` to have field `a`" has to be written with a concrete record parameter. Pinned by `test_generic_body_rejects_type_param_as_concrete_type`, `test_generic_body_rigid_rule_review_holes`, `test_generic_body_rigid_params_keep_generic_uses_working`, `test_generic_rigid_ids_do_not_collide_across_modules`, `test_generic_match_arm_impossible_for_instantiation_is_pruned` and `test_generic_specialisation_verifier_rejects_ill_typed_instantiation`.

## ADR-142: `unwrapOr` is typed `<T, D>(x: T | Error | Null, default: D): T | D`; a dropped generic original is not scanned for first-class generic uses

**Context.** The AnyVal survey's "blocked by a checker gap" group listed `std/object`'s `unwrapOr` and the `isError`/`isOk`/`isNull` predicates. `unwrapOr` was `<D>(x: AnyVal, default: D): AnyVal | D`, so its result carried no static type unless the caller annotated it. For the predicates, ADR-134 had kept `(x: AnyVal)` because a generic `<T>(x: T)` predicate breaks first-class uses. Re-probing found that `unwrapOr` needs no checker change: union-member inference binds `T` from `Int32 | Error` against `T | Error | Null`, and a bare `AnyVal` argument binds `T` to `AnyVal` (ADR-133). One of the predicate blockers was a false positive. `<T>(xs: T[]) => xs.filter(isError)` reported "generic function used as a first-class value", because step 3b of the monomorphizer scanned the generic ORIGINAL's body, where `T` is still rigid and ADR-134 cannot instantiate `isError`. That original is dropped and never lowered, and each specialisation rewrites its own copy at the concrete type.

**Decision.** `unwrapOr` becomes `<T, D>(x: T | Error | Null, default: D): T | D`, the shape of `get` and `at`. A first version used a single `<T>(x: T | Error | Null, default: T): T`. Review found two problems with it. A `null` default (`parse(s).unwrapOr(null)` over an `Int32 | Error`) no longer type-checked, because `T` had already bound to `Int32`. Over an `AnyVal` receiver, the default bound `T`: `j["a"].unwrapOr(5)` was an `Int32` with nothing checking the dynamic value, so a `String` behind the key was read as an integer and crashed. With an independent `D`, a same-typed default still collapses the result to `T` (`Int32 | Int32 = Int32`), a `null` default gives `T | Null`, and an `AnyVal` receiver gives `AnyVal | D`, which is dynamic (ADR-143). Step 3b skips the bodies of generic originals that step 4 drops (`is_dropped_generic_original`, which mirrors step 4's `keep` rule): originals not used as a value, not a boxed-fallback target, and not kept for importers. A kept original is still scanned, because its body is lowered with its type parameters unresolved.

The predicates and `length`/`isEmpty` stay `AnyVal`, with a comment at each definition. Retyping the predicates still needs generic function values that are first-class: `val p = isError` has no call to anchor `T`, and `if c then isError else isOk` / `[isNull, isError]` are rejected by the checker as a union of uninstantiated function types. `length` still needs a parameter type for "string, array, map or record". Overloads cannot express it: there is no "any record" parameter type, and an `AnyVal` argument is ambiguous between the overloads. Both are language features, deferred.

**Consequences.** `unwrapOr`'s result is the success type without an annotation when the default is a `T` (`parsePort(s).unwrapOr(80) + 1`). A default of another type gives `T | D` (`Int32 | String`), not `AnyVal | D`. Over an `AnyVal` receiver the result is `AnyVal | D`: arithmetic on it is dynamic, and binding it to an `Int32` slot is a checked unbox (ADR-143), so a wrong-kind value is a clear runtime fault; binding it to a type the default does not match (`val q: String = j["b"].unwrapOr(5)`) is a compile error. `unwrapOr` is no longer one of ADR-136's forwarding `AnyVal` functions: it forwards a typed `T`, so a function-containing value keeps its function type (`test_a_std_function_that_forwards_its_anyval_rejects_a_function_containing_value` now pins the rule with `jq`). A generic body can pass a generic predicate to a combinator (`xs.filter(isError)`) as long as the body is only specialised. Pinned by `test_unwrapor_is_typed_as_the_success_type`, `test_unwrapor_with_a_null_default_is_nullable`, `test_unwrapor_over_anyval_does_not_launder_into_a_concrete_slot`, `test_generic_predicate_passed_inside_a_specialised_generic_body`, and the `std/object` tests.

## ADR-143: An `AnyVal` value crossing into a concrete slot is a checked unbox; indexing an `AnyVal` reads an `AnyVal` (#536)

**Context.** `AnyVal` is assignable to every concrete type and back, and nothing checked the value on the way in. `dbl(j["a"])`, with `dbl` taking an `Int32` and `"a"` holding a `String`, read the string's pointer as an integer (#536). Codegen unboxed the payload (`lin_unbox_int32`, `lin_unbox_ptr`, a record projection) without looking at the tag. A second hole made it easy to reach: indexing an `AnyVal` (`j["a"]`) produced a fresh inference variable, which was then unified with whatever the read was used as. `j["a"].unwrapOr(5)` bound it to `Int32`, so the dynamic value was statically typed `Int32` and flowed into union-typed parameters where no conversion runs at all. The same variable let an `AnyVal` read reach a required-field record (`val p: T = arr[j]`) or a typed map (`f(b["listeners"])` with `f` taking `{ String: Int32 }`), which ADR-138 and ADR-055 reject for a value typed `AnyVal`.

**Decision.** Two rules:

- **Checked unbox.** A `Coerce` whose source is dynamic (`AnyVal`, an unresolved type variable, which after monomorphisation is a dynamic box, or a union with such a member, such as `AnyVal | Int32`) and whose target is concrete tests the value's runtime kind before unboxing (`emit_anyval_expect`). The target's primary tag is tested inline. Any other tag calls the cold `lin_anyval_expect`, which accepts the other valid encodings: an integer of another width that fits (range-checked, so `300` is not a `UInt8`), any number for a float, and a packed record or sum node for an object. Anything else is a runtime fault: `Runtime error: an AnyVal value used as Int32 is String (check it with `match v is Int32` first)`. A null is a kind error too (`... is Null`). The checked targets are the integers and integer literals, floats, `Boolean`, `String`, arrays, records and typed maps, and functions. Targets whose representation is the box itself (unions, generic parameters, handles, streams, promises) and `Null` are not checked, because nothing is reinterpreted there. Neither is a map with a type-variable key (the tag-aware `keys`/`values`/`entries` bridge, ADR-090). The check is also skipped in a match arm whose `is T` test already proved the value (`anyval_tested_in_block`: the single-predecessor true branch of a `CondJump` on an `IsType`/`MatchesSchema` of the same temp and type), so `match v is Float32 => v * k` tests the tag once.
- **Indexing an `AnyVal` reads an `AnyVal`** in user code, not a fresh inference variable. Arithmetic on it and on a union with an `AnyVal` member is dynamic (`lin_tagged_arith`, a clear fault on a non-number). A record literal's field may still be an `AnyVal` read where the record type wants a concrete field (`{ "type": r["type"], "message": r["message"] }` as an `Error`), because the literal is built fresh at the target's layout. The checker makes that conversion explicit (`coerce_literal_dynamic_parts`): each dynamic field value, map value or array element of a literal checked against a concrete slot is wrapped in a `Coerce` to the slot's type, so it is the same checked unbox, and the literal's own type becomes the concrete one. This goes through nested literals and through `if`/`match` branches and block tails, and covers a computed-key map literal's values (`{ [k]: j["a"] }` as a `{ String: Int32 }`). A union target with a dynamic member (`{ "x": Int32 } | AnyVal`) takes the literal as it is. Only a literal written directly where the type is expected is converted: a record built with a `...spread`, or returned from a lambda without a return type, keeps its `AnyVal` field type, and the mismatch error says so and suggests a typed `val` or a return annotation. The trusted stdlib keeps the inference variable: its wrappers rebuild typed records and maps from the runtime's `AnyVal` results (`"headers": r["headers"]`), often through `if` branches, where the record-field rule (ADR-093) and the `AnyVal -> { K: V }` rule would otherwise reject them.

- **A closure's return.** A closure declared with a scalar or `String` return whose body is an `AnyVal` value (`(): Int32 => v`) returns through the boxed closure ABI, and the caller reads the box as the declared type, so the lowering checks the box's kind before returning it.
- **A dynamic container with a record item.** `push(adj[i], { "to": j, "w": w })` with `adj` an `AnyVal` binds `push`'s `T` to the anonymous record, not `AnyVal` (`dynamic_container_record_item_bind`, shared by the checker and the monomorphizer). The rule applies only to `std/array`'s `push`, which returns nothing typed `T`: applied to any `<T>(arr: T[], item: T)` generic (`append`, `prepend`, a user function returning an element), it typed elements of a mixed array as the record and a read of one segfaulted. The container may still hold a flat scalar array (`Int32[]`) or a mixed one, so `lin_array_push` routes a flat destination through the converting `lin_push_dyn` instead of writing a 16-byte tagged slot into the flat buffer. A boxed record array has the same layout as the tagged array behind the `AnyVal`, so the container crosses with only the checked array unbox and the call specialises at the record instead of boxing every element (`lin_push_dyn`). Sealed or named records and scalars keep `T = AnyVal`, because their arrays are laid out differently and the crossing would copy the container.

We considered a compile-time error on every implicit `AnyVal -> concrete` crossing. That would break the decoding style the language is built around (`val n: Int32 = j["n"]`, passing a decoded field to a typed function), so the boundary stays implicit and becomes checked instead. We also considered checking the element types of arrays and the values of maps at the boundary, but that is an O(n) walk per conversion. A flat scalar array (`Int32[]`) is already converted element by element, with a fault on a non-number (#154). Other containers keep a shallow, kind-only check (see Consequences).

**Consequences.** u9-style programs (`dbl(j["a"])`, `val b: Int32 = id(j["a"], 5)`) fault with a clear message instead of printing garbage or crashing. A well-typed value costs one inline tag compare per crossing, and the fault path is out of line. Breaking for user code, but only as a type tightening: an `AnyVal` read bound to a record with a required or concretely typed optional field, or to a typed map, is now a compile error, as it already was for a value declared `AnyVal`. Narrow it first (`match e is T => ...`) or decode it (`T.fromJson(e)`). Remaining gaps: an `AnyVal` passed to a union-typed slot (`Int32 | String`) is not checked, and a boxed-element container (`String[]`, `{ String: Int32 }`, a record field) is checked only for its own kind, not for its elements' kinds. Function values are not converted either: a `(Int32) => AnyVal` is accepted as a `(Int32) => Int32` (and an `(AnyVal) => AnyVal` as any function of the same arity), and the caller reads the returned box as the concrete type; a `(Int32) => Int32` accepted as an `(AnyVal) => Int32` receives a box where it reads an integer. Rejecting these breaks established code (an `(AnyVal) => AnyVal` router passed to `std/http`'s `serve`), so the fix is a checking wrapper around the function value. A closure declared with an array, record or map return whose body is an `AnyVal` is not checked yet either. Both are listed in docs-site/KNOWN_ISSUES.md (#552). Pinned by `test_anyval_into_a_typed_slot_is_a_checked_unbox`, `test_unwrapor_over_anyval_does_not_launder_into_a_concrete_slot`, and the narrowed forms in `test_anyval_element_bound_to_record_does_not_leak`, `test_sealed_record_union_tail_param_no_per_iteration_leak`, `test_tco_loop_union_param_thread_no_leak_or_uaf` and `test_json_object_field_used_as_typed_map`.

## ADR-144: Functions that run on another thread may not reach shared mutable module state; `Error`'s tag is the literal `"error"` (#736, #737)

**Context.** ADR-022 rejects an `async` thunk that captures a `var`, or names a module-level `var` in its own body. Two gaps remained. (1) A thunk could reach module state indirectly, by calling a top-level function that reads a global. The check also did not cover `parallel`, `retry`, `poolAsync` or `worker` handlers. (2) A module-level `val` holding an aggregate (`val g: Tree[] = [...]`) is one program-wide value. Lin's reference counts are not atomic, so four tasks and the main thread all reading fields of `g` raced on its counts and freed it early (a heap use-after-free under ASan, #737). §24.7.4 already called mutation of a shared aggregate a data race. In practice even reads race, because a read takes a reference.

**Decision.** The checker (`checker/thread_globals.rs`, run once per module after checking) finds every function that runs on another thread: the thunk arguments of `async`, `parallel`, `retry` and `poolAsync`, the handler and shutdown handler of `worker`, an emitter handler, and their `lin_*` intrinsic forms. For each one it walks the body, and the bodies of the same module's top-level functions it calls (transitively, each visited once). It reports the first *hazard* it finds, with the call chain (`through `work` -> `sumT``). A hazard is:

- a module-level `var`, or
- a module-level `val` (or destructured binding) whose type is not immutably shareable, unless its initialiser is `frozen(...)`. Immutably shareable means a scalar, `String`, a literal type, `Null`, a function, `Shared<T>`, `Promise`, an opaque handle, or a union of these.

A `val` read narrowed to a shareable type (`if re is Error then .. else isMatch(re, s)` over a `Regex | Error` global) is not a hazard, and neither is a module-level value passed as the spawn argument itself (`parallel(tasks)`), since the calling thread reads it. A direct `var` use in an `async` thunk is still reported by ADR-022, so it is not reported twice. The fix the error suggests is `frozen(...)` for read-only data (immortal, so concurrent reads never write a count), `Shared<T>` for state threads update, or a local `val` captured by the thunk (async copies or retains captures under the transfer rules, §24.6.6).

We considered freezing or deep-copying every reachable global at the spawn point instead. Freezing silently makes a user's global immortal and read-only, so a later `push` from the main thread faults. A deep copy at each spawn is a hidden O(size) cost, and the thread would no longer see the same value. A compile error is sound and explicit, and the corpus (stdlib, examples, benchmarks) needed one change: `benchmarks/worker_roundtrip.lin` now keeps its accumulator `var` in a worker factory instead of at module level. About twenty integration tests that read module-level records or arrays from a thunk, or kept a worker's state in a module-level `var`, were rewritten to pass the value in (so the thunk captures it) or to use a worker factory.

**Limits.** Calls into other modules are not followed, since their bodies are not in this module's typed IR. A function value passed in as a parameter is not followed either. Both are documented in §24.2.1.

**`Error`'s tag.** `resolve::error_type()` now types `Error` as `{ "type": "error", "message": String }`, with the tag a literal. `is Error` has always tested `"type" == "error"` at runtime (ADR-031). With a `String` tag, a `P | Error` function could return `{ "type": "parse", ... }`. That value type-checked as the `Error` member, but at runtime it took the `else` arm, and the lowering read the error record as a `P` and crashed (#736). The record literal in a `T | Error` return position now has to carry the literal tag, and a mismatch gets a hint (`compat::explain_walk`). Stdlib and example code already used `"error"` everywhere except one test fixture.

**Consequence.** Both rules are type-level tightenings. Programs that relied on them were unsound: they raced, or they took the wrong match arm.

## ADR-145: `&&` and `||` take only Boolean operands; Lin has no truthiness (#841)

The operands of `&&` and `||` must be `Boolean`, `Boolean | Null` (an absent flag), or a type the checker cannot resolve statically (a type variable, `AnyVal`, `Never`). Any other operand (a String, a number, an array, a record) is a compile error that names the explicit test to write instead (`s != ""`, `n != 0`, `is String`).

Before this the checker accepted any operand and codegen coerced it to `Bool`, which evaluated false for every String, number and array, so such code compiled but always took the false branch. No truthiness was ever specified (spec §8 only says the operators short-circuit), and nothing in stdlib, examples or benchmarks relied on it. Breaking for user code that did.

## ADR-146: Record immutability is inferred whole-program; an immutable layout's fields are constants (#885)

**Context.** Records are reference types: `val b = a; a["x"] = 1` is visible through `b`. Every pass therefore assumed any call or store might change any record field, which costs a reference per borrowed field read and a reload per use. Idiomatic Lin almost never writes a record field: over the examples, benchmarks, stdlib tests and RAPTOR, 935 of 949 record layouts are never written, and every stdlib layout is immutable. A count of write instructions per static type is not sound, though: an object can be written through an `AnyVal`, a boxed union, a generic box or an alias with another static type (58 layouts in the integration suite).

**Decision.** `lin_ir::immut` computes, over the lowered IR of the entry module and every import, the record layouts no instruction can write after construction, and the compiler may treat a field of such a layout as a constant of the object. This is a compiler invariant: any new way of writing a record field after construction (a lowering path, a runtime function, an intrinsic) must be a write the analysis sees, and `LIN_VERIFY_IMMUT=1` is the check that it is. The model is in `docs/COMPILER.md`; the points that were decisions:

- *The unit is the physical layout, keyed by codegen.* The key is built from the same descriptor rows codegen emits (`Codegen::record_layout_key`), coarser than or equal to both the descriptor identity and the runtime's `named_desc_same`. A key finer than the runtime's alias test would let an unbox alias two layouts the analysis keeps apart; the first version made that mistake for sum-typed fields.
- *Copies are not aliases.* A conversion between two record layouts copies (ADR-118, ADR-140), so only identity conversions and untyped def-use edges alias layouts. Nested records are shared where their own layouts agree, which is the same key.
- *Dynamic values are tracked by value flow, not by type.* One class for all of `AnyVal` made a third to a half of all layouts depend on no dynamic write existing anywhere. Each dynamically typed temp is its own class with directed edges; only what reaches a dynamically typed heap slot, a capture or unseen code is in the global class. Unifying an argument with its parameter (instead of a directed edge) would make everything ever printed one value; merging a class with a box that cannot hold a record (`String | Null`) would join unrelated values; a store through one alias must be visible through the others, so a stored-into class is merged with the classes its value came from.
- *Read-only runtime calls are derived* from the audited ownership tables, not listed again.
- *The fact is a property of the program, not of the type.* A layout can be immutable in an application and written in its tests. Behaviour is identical; only the generated code differs. Making mutation an opt-in on the type (`mut`, option E of #885) is left open and is to be decided before a layout's representation depends on the fact (#886).

**First consumers.** A borrowed read out of an immutable, pinned record needs no reference of its own across calls and stores (`rc_insert::immutable_pinned`, mirrored in `rc_exact`); `redundant_read` keeps such reads available across calls. Marking the field load `!invariant.load` was tried and removed: it measured no gain and is unsound. The metadata survives inlining, so a callee's load of `w["x"]` inlined into a loop that rebuilds `w` in one reused entry-block slot (an escape-proved stack record, a destination-passing shell, a by-value temp) can be hoisted above the store that initialises it. A fact about the object is not a fact about the address. The consumer that pays is ADR-147. Measured results are in `docs/PERFORMANCE.md`.

**Consequences.** One field write anywhere in a program, including in a dependency, makes that layout mutable everywhere; `LIN_IMMUT_REPORT=1` names the write. `.lin-cache` is unaffected (it holds typed modules; the fact is computed over IR rebuilt on every build). A per-module object cache would need the verdicts of the layouts a module mentions in its key. Pinned by `crates/lin/tests/immutability.rs`.

## ADR-147: An immutable all-scalar record is held by value where it is only read (#885)

**Context.** A record of a few scalars (a VM instruction, a point, a cursor, a `{ found, index }` result) was always a counted heap object: built by an allocation, shared by a reference count, freed by its last release. Three narrower mechanisms already avoided that in special cases: stack promotion of a literal that provably never leaves its frame (`escape`), destination passing for a returned record with a heap field (#806), and the register pair for `Scalar | Object` (#850). None covered an all-scalar record returned from a function (four allocations per iteration in `benchmarks/micro_copy_return.lin`), and an element read out of an array took and dropped a reference per read (15-25% of the bytecode benchmark's gap to Rust). With ADR-146 the compiler knows which layouts are never written, and for those value and reference semantics cannot be told apart.

**Decision.** A value of an immutable, all-scalar layout of at most 8 fields is held by value (`Repr::Copy`) in every function where it is only read, and stays a counted heap reference wherever it is kept. The mechanism is in `docs/COMPILER.md`; the points that were decisions:

- *Per value, not per type.* The rule is keyed on the layout (eligibility) and decided per carry class (use). Holding every value of the layout by value would make each store of one into an array, a parent record, a closure or a box allocate a fresh copy, where today it shares the object with one retain: copy-on-store loses on the partition / filter / groupBy shapes (representation plan, section 1.3, +58%). So a class that is stored anywhere is left exactly as it was, and the heap object remains the stored form. Arrays and parent records still hold pointers; an inline array form is #886.
- *One representation for the three earlier mechanisms' all-scalar cases.* A by-value temp is entry-block storage shaped like the packed object, which is what a stack-promoted literal already was, so field reads, tag tests and copying conversions are the packed ones unchanged. Value semantics are in the transfers: a phi, a tail-call argument and a `$copy` return copy the payload. The escape pass keeps only what immutability cannot give it (a non-escaping literal of a written layout).
- *The ABI stays a pointer.* A by-value parameter is a pointer the callee reads in place and never keeps; a by-value result is written through a destination pointer by a second entry (`f$copy`), as destination passing does. Every existing way of calling a function (closure wrappers, the boxed ABI, typed closure entries, the runtime) is untouched, and a function reached indirectly simply receives a heap record. A caller that holds a heap record passes it as it is; one that holds a copy passes its storage. Scalarised arguments in registers would save a store and a load per word at a non-inlined call; the storage is promoted to registers whenever the call is inlined, which is where the hot paths are.
- *Width.* A snapshot of a heap object loads every field, so the limit is 8 fields (one cache line). It is not a measured cliff: through a non-inlined call, by value was 1.3 to 4 times faster than by reference at every width from 2 to 16 words (the reference form pays an allocation per returned record), and an element snapshot handed to a non-inlined reader was 20-25% faster up to 8 words (`docs/PERFORMANCE.md` 5.34). The limit bounds the cost of a snapshot few of whose fields are then read.
- *A tail call is a copy.* The previous stack promotion reused one slot per literal across the iterations of a self tail call, so a parameter passed on to another slot, or read after the literal replacing it was built, saw the next iteration's value (`rotate(n - 1, b, { ... })` returned the wrong answer). By-value arguments are snapshotted into storage owned by the parameter slots, all read before any is written. Where a record cannot be held by value (a written layout, or one wider than the limit), the escape pass keeps the reused slot only in the shape that is sound: one parameter in the class, the literal built last in its block and passed straight to that parameter's slot. Any other record carried round a tail call is built on the heap.

**Consequences.** Whether a value is held by value depends on the whole program twice: one field write anywhere makes the layout mutable (ADR-146), and one keeping use makes that value a reference. Neither changes behaviour. `LIN_COPY_REPORT=1` names the use. `LIN_VERIFY_RC=exact`, ASan and `LIN_VERIFY_IMMUT=1` cover the pass over the whole suite; `crates/lin/tests/integration_topics/copy_records.rs` pins the semantics (snapshots, tail-call slots, merges, returns, escapes, threads, generics, the width limit, no allocation for a returned record).

## ADR-148: Literal unions are held as `Int32` / `String` after type checking (#920)

**Decision.** After type checking, a union whose members are all integer literals (each fitting `Int32`) is replaced by `Int32`, and a union whose members are all string literals by `String`, everywhere in the typed IR the lowerer and monomorphizer see (`lin_ir::lit_erase`). This is a representation choice, not a language change: the checker still enforces membership at every source-level assignment, call and return.

**Why.** Such a value is one of a fixed set of scalars or strings, yet it was a heap `TaggedVal*` (and, as a record field, a 16-byte tagged slot). Erasing to the carrier type makes values unboxed and unreferenced, equality and `match` plain integer or string compares, record fields plain scalar or string slots, and arrays flat. Every boundary (print, interpolation, `AnyVal`, mixed unions, JSON, thread transfer) is the existing crossing for `Int32` / `String`, so none needed new code.

**Invariants.**
- The pass runs on the entry module and every import before monomorphization, so both sides of a call agree.
- Positions that validate at run time keep the declared type: the `fromJson` target and its named definitions, `is`/`has` pattern types. A `fromJson` of an out-of-set value is still rejected.
- `Map` key types are not erased (a closed non-negative integer-literal key selects the dense layout).
- A read through a union-typed receiver (a sum discriminant, a field present in every variant) produces a boxed union from the variants, so it keeps its type and is converted by an explicit `Coerce`.
- `LIN_NO_LIT_ERASE=1` restores the boxed form; `crates/lin/tests/literal_unions.rs` requires both builds to print the same output.

**Not done.** The issue proposed a small-integer index for string unions (integer compare, no string at all). That needs a new carrier type plus table-driven printing, JSON and equality in the runtime descriptors. The #886 experiment measured -10.4% Ir on interp for a non-string `Token.kind`; erasing to `String` only removes the penalty of writing the union (see `docs/PERFORMANCE.md` 5.36).

## ADR-149: A module-level scalar array nothing resizes is static storage; a small constant-trip tail loop is inlined and unrolled (#885)

**Context.** nbody keeps its bodies in seven module-level `Float64[]` of length 5. Each was a heap `LinArray` behind a global pointer, so every element access loaded the pointer, the header's length and its data pointer, and the compiler could not tell two of the arrays apart. Rust, with `[f64; 5]`, unrolls the pair loop and keeps the bodies in registers; Rust with `Vec<f64>` and slices of unknown length runs at Lin's old speed, so the gap was the missing compile-time length and distinctness, not the array form (PERFORMANCE section 5.37). A hand-edited IR with the arrays static reached only 1.6x Rust: the pair loop, a self tail call, is a loop LLVM neither inlines into a constant-argument caller nor unrolls.

**Decision.** Two parts, each useless without the other on nbody.

1. `lin_ir::static_array` chooses the arrays of the entry module that are static: a `val` whose initialiser is an array literal of flat scalars (at most 4096), stored once by the module initialiser in a block that cannot run twice, and used only by element reads and writes, `length`, retain and release, and passes to direct-call or self-tail-call parameters that are themselves used only that way (a greatest fixed point). Anything else keeps a heap array. Codegen gives a chosen array a constant immortal `LinArray` header whose length, capacity and data pointer are constants, pointing at a private mutable `[N x T]` buffer; the literal's elements are stored into the buffer where the heap array used to be built, and `GlobalValGet` yields the header with no load. The array is still a `LinArray`, so every runtime function and generated sequence that takes an array works on it, and retain/release on the immortal count are no-ops. Because the header is constant LLVM folds the length and data pointer of every access (including inside `set$Float64` once inlined), removes the bounds checks, and knows two static arrays are different objects.
2. `lin_ir::unroll_hint` marks a plain function `alwaysinline`, and its back edges `llvm.loop.unroll.full`, when it tail-calls itself, has at most 160 IR instructions, has an integer parameter compared with a constant that is only passed on unchanged or advanced by a constant, and is called from at most three places that each pass a constant within 16 of that bound. A thin driver (at most 24 instructions, no loop, every call to a hinted function) is marked `alwaysinline` too: left as a call it was too large for the inliner after its callees unrolled, and it kept the arrays in memory across the call. Global inliner and unroller thresholds are untouched: raising them globally made dijkstra 24% slower.

**Alternatives rejected.** Raising `-inline-threshold`/`-unroll-threshold` globally: reaches 1.23x on nbody and regresses dijkstra by 24%. Unrolling hints without static arrays, or static arrays without the hints: both stay at about 1.6x. A new IR instruction for the static array: the verdict is a side table the code generator reads, so no pass after the analysis needs to know. Making the header writable and loading from it: LLVM could not fold the length through the runtime calls that take the header.

**Consequences.** `LIN_STATIC_ARRAY_REPORT=1` prints each module-level array and either `static` or the first use that kept it a heap array; `LIN_NO_STATIC_ARRAY=1` and `LIN_NO_UNROLL_HINT=1` turn the parts off. Only the entry module's arrays are considered (nothing else can reach its globals). Printing, pushing, returning, storing, capturing by a worker, boxing and passing to an imported function keep an array on the heap. An out-of-range access still faults at its source location; a negative index still faults. Pinned by `crates/lin/tests/integration_topics/static_arrays.rs`.
