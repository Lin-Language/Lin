# Lin Compiler Architecture

This document describes the native-code compilation pipeline: `lin build`. It covers the design of each stage, the data structures passed between them, the runtime ABI, and the mid-level IR.

---

## Overview

```
source.lin
  └─ lin-lex       Lexer           source → Token[]
  └─ lin-parse     Parser          Token[] → Module (surface AST)
  └─ lin-check     Type checker    Module → TypedModule
  └─ lin-ir        Lowering        TypedModule → LinModule (flat 3-address IR)
       └─ liveness Liveness        backwards dataflow → per-instruction live sets
       └─ rc_insert ownership      LinModule → LinModule (retain/release derived from liveness; always on, PERFORMANCE.md § Ownership insertion)
       └─ rc_elide RC elision      LinModule → LinModule (paired Retain/Release removed)
  └─ lin-codegen   LLVM backend    LinModule → LLVM IR (via inkwell)
       └─ O2 passes                LLVM IR → optimised LLVM IR
       └─ emit .o                  LLVM IR → object file
  └─ cc link       Linker          .o + liblin_runtime.a → native binary
```

The orchestration lives in `crates/lin-compile/src/lib.rs`. Once every module of the program is lowered, the entry module and each imported module (stdlib included) go through one post-lowering pass list, `lin_ir::pipeline::run`: shell-free resolution, ownership insertion, RC elision, escape analysis, redundant-read elimination, box/unbox cancellation, closure-return unboxing, bounds-check elision, the two map fusions, and the flat-nullable assertion. There is no per-module reduced list; a pass that cannot run on imports would be switched off inside `pipeline::run` with the reason written there. **`LinIR` (`lin-ir`) is the sole lowering path**: `lin-codegen` consumes the flat `LinModule`, never `TypedModule` directly. (A legacy TypedAST-direct backend existed behind `LIN_USE_IR=0`; it was removed once the IR path reached parity, shrinking `codegen.rs` from ~7,700 lines to a module tree — see Stage 5.)

---

## Stage 1 — Lexer (`lin-lex`)

The lexer produces a flat `Vec<Token>` from source text. Each token carries a `Span` (byte-offset range in the source).

Key behaviours:
- Synthetic `Indent` / `Dedent` tokens track block boundaries at two-space level changes.
- Indentation synthesis is suppressed inside balanced `{ }`, `( )`, `[ ]` — allowing multi-line object literals and function arguments without spurious block tokens (ADR-001).
- `InterpString(Vec<InterpPart>)` is a single compound token whose `Expr` parts each carry their own sub-token stream; the parser recurses into them (§ String interpolation token).

---

## Stage 2 — Parser (`lin-parse`)

The parser is a hand-written recursive-descent parser that produces a `Module` (surface AST). Every AST node carries a `Span`.

**Error recovery**: After a parse error on a statement, the parser calls `synchronize()`, which discards tokens until it reaches a statement boundary (`Newline`, `Dedent`, or a keyword that starts a new statement). This allows multiple errors to be reported per compile run rather than halting after the first.

**"Did you mean" diagnostics**: The parser detects and emits context-specific `help` annotations for common mistakes:
- Unquoted object keys: `{ name: 1 }` → suggests `"name"`
- `=` in expression context → suggests `==`
- Missing `else` on an `if` expression

---

## Stage 3 — Type Checker (`lin-check`)

The type checker validates the surface AST and produces a `TypedModule` containing a typed version of every expression.

### Call arity

Every call whose callee has a known function type is arity-checked here (too few / too many arguments; a trailing comma makes a partial application). The bare `Function` annotation carries an explicit `opaque` marker on `Type::Function` and is the only type that accepts any arity. A callee whose type is still a type variable at check time (a lambda parameter used as `f(1)`) cannot be checked here; if it is later specialised to a function needing more arguments, the same "Too few arguments" error is raised during lowering. That error therefore appears in `lin build` but not in `lin check` or the language server.

### Input / output

```rust
Checker::new().check_module(&module) -> Result<TypedModule, Vec<Diagnostic>>
```

`TypedModule` is serialisable (`serde` + `bincode`) for the module cache.

### Type representation (`types.rs`)

```
Type::Null | Bool
     | Int8 | Int16 | Int32 | Int64
     | UInt8 | UInt16 | UInt32 | UInt64
     | Float32 | Float64
     | Str
     | Array(Box<Type>)
     | FixedArray(Vec<Type>)
     | Object(IndexMap<String, Type>)
     | Union(Vec<Type>)
     | Function { params: Vec<Type>, ret: Box<Type> }
     | Iterator(Box<Type>)
     | TypeVar(u32)          -- unification variable; must be solved before codegen
     | Never                 -- bottom type (unreachable branches)
```

### Typed IR (`typed_ir.rs`)

Every expression is lowered from `Expr` (surface) to `TypedExpr` (typed):

```
TypedExpr::IntLit(i64, Type, Span)
         | FloatLit(f64, Type, Span)
         | StringLit(String, Span)
         | BoolLit(bool, Span)
         | NullLit(Span)
         | LocalGet { slot: usize, ty: Type, span }
         | LocalSet { slot: usize, value: Box<TypedExpr>, ty, span }
         | BinaryOp { left, op: BinOp, right, result_type, span }
         | UnaryOp { op, operand, result_type, span }
         | Coerce { expr, from: Type, to: Type, span }    -- implicit numeric widening
         | Call { func, args, result_type, is_tail: bool, span }
         | If { cond, then_br, else_br, result_type, span }
         | Match { scrutinee, arms, result_type, span }
         | Block { stmts, expr, ty, span }
         | Function { params, body, ret_type, captures, span }
         | MakeObject { fields, spreads, computed_fields, order, ty, span }
                                                         -- computed_fields: `[k]: v` entries (maps only);
                                                         -- order: entries in source order (ADR-027)
         | MakeArray { elements, ty, span }
         | Index { object, key, result_type, span }
         | IndexSet { object, key, value, span }          -- arr[i] = v / obj[k] = v
         | FieldGet { object, field, result_type, span }
         | StringInterp { parts, span }
         | Is { expr, pattern, span }
         | Has { expr, pattern, span }
```

An object literal's entries live in three vectors — static `fields`, `spreads`, and runtime `computed_fields` — and `order: Vec<ObjEntry>` (`Field(i)` / `Spread(i)` / `Computed(i)`) records their **source order**. Lowering evaluates the entries and codegen inserts/merges them in that order, so a later entry overrides an earlier one (spec §3.3). An empty `order` (a literal synthesized by the compiler) means the legacy spreads → fields → computed order.

Variables are **slot-indexed** rather than name-indexed. `LocalGet { slot }` refers to the binding at slot `slot`; closures record the `outer_slot` of each captured variable. This eliminates name-lookup overhead in codegen.

### Key checker passes

The `Checker` is one `impl` split across a `checker/` module tree by concern: `checker/mod.rs` (struct + `check_module` + module-level passes), `stmt.rs`, `expr.rs` (expression inference), `ops.rs` (binary/unary), `call.rs`, `function.rs`, `pattern.rs`, `intrinsics.rs`, `helpers.rs` (free functions), `thread_globals.rs` (the ADR-042 check that a function run on another thread reaches no shared mutable module state). The passes below cross-cut those files.

| Pass | Where | What |
|------|-------|-------|
| Type resolution | `resolve.rs` | Converts surface `TypeExpr` → internal `Type`; handles generic substitution |
| Bidirectional inference | `checker/expr.rs` | `check(expr, expected)` pushes types down; `infer(expr) → Type` synthesises bottom-up |
| Numeric widening | `widen.rs` | Binary ops emit a `Coerce` node when one operand needs widening |
| Structural compatibility | `compat.rs` | `is_compatible(value_ty, target_ty)` — used for assignments, call-site checking |
| Flow-sensitive narrowing | `checker/expr.rs` | After `is`/`has` tests, refines union types in true branches; a literal-type test narrows `String`/`Int32` to the literal(s) (ADR-010) |
| Exhaustiveness checking | `exhaustiveness.rs` | Maranget matrix-decomposition algorithm; produces a counterexample witness if non-exhaustive |
| TypeVar zonking | `zonk.rs` | Post-inference walk that replaces all solved `TypeVar(id)` with their concrete types; unsolved vars are errors |
| Closure analysis | `checker/function.rs` | Identifies free variables; mutable `var` captures become heap cells (`is_mutable: true`) |

### Type size limit

A `Type` is a tree: every type a declaration names is written out inside it, except one already being written out, which stays `Named`. Types that all refer to each other are therefore copied once per path between them, and the tree grows exponentially with their number (#1252). `resolve::expand_named_body` counts the nodes of each expansion and fails past `TYPE_SIZE_LIMIT` (1,000,000), which the checker reports once and stops at.

The count depends only on the declarations, so the command line, the language server and every importer agree. The limit is a safety net against using up the machine, not a bound on checking time: eight types that each name the next two are accepted (about 1.8 GB and half a minute to check), nine are refused (they would need over 6 GB). The largest expansion among the repository's programs is under 500 nodes.

### "Did you mean" diagnostics

For undefined variables, the checker computes the Wagner-Fischer edit distance between the missing name and all names in scope, and emits a `help` annotation if any is within distance 2. The same mechanism fires for missing object fields on known-shape types.

### Module cache

`lin-compile` caches `TypedModule` by source hash:

```
.lin-cache/m-<compiler build>/
  <key>.typed    -- bincode-serialised TypedModule
  <key>.sig      -- bincode-serialised ModuleSignature
```

Each compiler build has its own directory (`cache_dir.rs`). The process that creates one removes the entries of all but the two most recently written other builds. A directory over 1 GB loses its least recently used entries, checked on one write in 256. Only files named like entries are removed, and a missing entry is an ordinary miss, so several `lin` processes can share a cache.

Every cache file starts with a stamp (magic + `CACHE_FORMAT_VERSION` + compiler version + compiler fingerprint); a mismatched stamp is a cache miss. `CACHE_FORMAT_VERSION` is bumped whenever a serialised type changes shape (bincode is not self-describing) — it is currently 15 (v15: `Type::Named` carries a module-qualified declaration id and `TypedModule`/`ModuleSignature` gained `module_tag` and `decls`, § Declaration identity; v12/v13: `TypedModule.sum_aliases`, the sum aliases a module registered, which a cache hit re-registers; PERFORMANCE.md § Nullable sum children; v14: the list also holds the module's sealed record aliases, PERFORMANCE.md § Nullable record fields in sums). The compiler fingerprint (`LIN_COMPILER_FINGERPRINT`, hashed by `lin-compile/build.rs` over the `.rs` sources and `Cargo.toml` of the six crates lin-common, lin-lex, lin-parse, lin-check, lin-ir and lin-compile, the `stdlib/*.lin` sources (dot-directories such as `stdlib/.lin-cache` are skipped), the workspace `Cargo.toml`, and `Cargo.lock`) is also folded into the cache key and stamp, so any ordinary compiler or stdlib change invalidates old caches automatically (issue #138). A module's cache key is its source, the resolved-signature hashes of its imports and its identity tag (§ Declaration identity: a hash of its path relative to the entry module's directory). The tag does not depend on the source text, so editing only a comment in a module changes that module's own key but leaves every dependent's key alone (the signature hash is unchanged).

A `ModuleSignature` is just the exported `name → Type` map. Dependents only need the signature to verify their own usage; if the signature is unchanged after a source edit, dependents are not re-checked even if the implementation changed (analogous to Haskell `.hi` files).

---

## Stage 4 — Flat IR (`lin-ir`)

`LinIR` is a flat 3-address IR sitting between `TypedExpr` (tree-shaped) and LLVM, and it is the **only** path into codegen. It makes control flow explicit so analyses (liveness, RC elision) can run before LLVM, and so codegen has a single uniform shape to walk.

### Design principles

- **No nested expressions**: every sub-expression result is a named `Temp(u32)`.
- **Explicit basic blocks**: each `BasicBlock` is a list of `Instruction`s ending with exactly one `Terminator`. Loops (`for`/`while`/`map`/`filter`/`reduce`) lower to real CFG (header/body/exit blocks with `CondJump`/`Jump` back-edges), so the IR is genuinely optimizable rather than a tree of opaque calls.
- **Merge points via `Phi`**: block merges use an explicit `Phi` instruction carrying `(value, predecessor block)` incomings; codegen emits a real LLVM `phi`. (Straight-line/`Bind` copies are still used where a single definition reaches the merge.)
- **Explicit RC**: `Retain { val, ty }` and `Release { val, ty }` instructions are emitted by the lowering pass and removed by the RC elision pass where provably redundant.

### Identity types

```rust
Temp(u32)     -- SSA value within a function
BlockId(u32)  -- basic block within a function
FuncId(u32)   -- function within a module
```

### Instructions

```
Const { dst, val: Const }
Copy { dst, src }
Phi { dst, incomings: Vec<(Temp, BlockId)>, ty }   -- merge-point value
Unary { dst, op, operand, ty }
Binary { dst, op: BinOp, lhs, rhs, operand_ty, ty }
Coerce { dst, src, from_ty, to_ty }
Call { dst, callee: CallTarget, args, ret_ty }
CallIntrinsic { dst, intrinsic: Intrinsic, args, ret_ty }
MakeClosure { dst, func: FuncId, captures, ret_ty }
MakeObject { dst, fields, spreads, computed_fields, order, ty, stack }   -- entries emitted in `order` (source order)
MakeArray { dst, elements, elem_ty }
Index { dst, object, key, result_ty }
IndexSet { object, key, value, ... }               -- arr[i] = v / obj[k] = v
FieldGet { dst, object, field, result_ty }
EnvCapture { ... }                                 -- read a captured value from the closure env
ArrayLenCheck { ... } / ObjectRest { ... }         -- destructuring support
GlobalValGet / GlobalValSet { ... }                -- top-level non-fn val slots
MakeCell / CellGet / CellSet { ... }               -- heap cells for mutable `var` captures
Retain { val, ty }
Release { val, ty }
IsType { dst, val, ty }                            -- tag test; a literal type (`is "r"`, `is StopId`) is lowered to value compares instead (ADR-010)
HasPattern { dst, val, pattern: HasDesc }
Box { dst, val, ty }
Unbox { dst, val, result_ty }
Bind { dst, src, ty }
Panic { msg }
```

### Terminators

```
Return(Option<Temp>)
Jump(BlockId)
CondJump { cond, then_block, else_block }
Switch { val, cases: Vec<(u8, BlockId)>, default }   -- O(1) tag dispatch
TailCall { args }                                     -- TCO loop-back
Unreachable
```

### Lowering pass (`lower.rs`)

`lower_module(typed: &TypedModule) -> LinModule` lowers the main module; `lower_import_module(typed, module_key)` lowers an imported module (named functions + `__valref`/`__val` wrappers over once-initialised module globals, no `main`, symbols prefixed by the mangled module key). Both perform a single tree-walk:

- Statements → sequences of instructions in the current block.
- `If` → `CondJump` to then/else blocks, with a `Phi` at the merge block selecting each branch's result.
- `Match` → a sequence of pattern-test blocks, each with a `CondJump` to body or next arm; exhaustion falls through to a `Panic`.
- Loops (`for`/`while`/`map`/`filter`/`reduce`) → explicit CFG: a header block testing the bound/condition, a body block that calls the body-closure temp, accumulator handling for map/filter/reduce, a back-edge `Jump`, and an exit block.
- Nested `Function` nodes → lifted into new `LinFunction`s; the outer function emits `MakeClosure`. Captured `var` bindings become heap cells (`MakeCell`/`CellGet`/`CellSet`).
- `StringInterp` → a chain of `CallIntrinsic(ToString)` + `CallIntrinsic(StringConcat)` instructions.

The lowerer emits no reference counting: no `Retain`, `Release`, `CloneBox` or guarded shell free (a `debug_assert` in `FuncBuilder::emit` enforces it). Every reference count in the program is placed by the ownership pass below (PERFORMANCE.md § Ownership insertion).

### Liveness analysis (`liveness.rs`)

Standard backwards dataflow over basic blocks:

```
live_in[b]  = use[b] ∪ (live_out[b] − def[b])
live_out[b] = ∪ { live_in[s] | s ∈ successors(b) }
```

Iterated to fixpoint. Also computes per-instruction `live_before` sets (live set immediately before each instruction) used by the RC elision pass.

### Ownership insertion pass (`rc_insert.rs`, PERFORMANCE.md § Ownership insertion)

Derives `Retain`/`Release` from two per-instruction facts instead of the lowerer's scope frames: what each *definition* gives the function (`Owned` +1, `View(parent)`, `Stable`, `RetainAtDef`, `Phi`, `Immortal`) and what each *use* does to its operand (`Borrow` or `Consume`). Per alias class (`Copy`/`Bind`/identity `Coerce` share one count) the rule is Perceus: an owning class holds one token exactly while it is live; a consume that is not the last use retains first, the last use moves the token, a borrow-only last use is followed by a release, and a class that dies on one arm is released on that edge (edges are split when the target has other predecessors). A view (a `FieldGet`/`Index` result) stays valid because every use of it is also a use of its parent; a view live across a call or store pins its own reference at the read. Conversions are taken from `conv::convert` (a fresh unbox or projection is an owned result, a borrowed unbox is pinned, an alias `Box` of a string/array/map whose uses are all borrows keeps its payload alive until the shell is freed). Self tail calls are modelled (a tail argument is a consume marked `fresh`, a passed-through parameter costs nothing), and a borrowed union read keeps its container alive until its last use. Boxed unions (`TaggedVal*`) are classes too: each holds a 16-byte shell and a payload reference (an owned call result / clone / scalar box holds both, an alias box of a string / array / map holds the shell only and keeps its payload class alive, a parameter or slot read holds neither); an array element store takes the payload only, a return / phi edge / cell / closure capture takes the whole box (the last use of an owner moves it, an alias box is retained first, anything else is cloned and the operand redirected). `box_shell` resolves guarded frees against a call result when the callee provably cannot hand back its union argument (an indirect call: when no function of the program, imports included, can); the same facts decide whether a call result is an owned class. The pass is the sole source of RC (PERFORMANCE.md § Ownership insertion, stage 9 items 8-9): the lowerer emits none, so its derivation is the only one. A class the pass leaves *untaken* (a def or use outside its tables) would get no RC at all, so compiling it is an internal compiler error that names the function, the value's type and the reason. It is a compile error of that file (`CompileError::Internal`), not a panic, so `lin test` still runs and reports the other files. `LIN_RC_INSERT_STATS=1` is diagnostics only: it prints the counts first, and the compilation still fails. `LIN_RC_INSERT_FORCE_UNTAKEN=<substr>` treats every class of the matching functions as untaken, which is how the tests exercise that path. `scripts/rc-untaken-check.sh` reads those counts over the corpus CI runs the RC verifiers on, plus every benchmark, compare workload, example project, docs-site program and the inline programs of `crates/lin/tests/integration.rs` (extracted by `scripts/extract-inline-programs.py`), and fails when any class is untaken, naming each reason (a CI step). `LIN_RC_INSERT_WHY=bad` prints an `[rc-bad]` line per untaken class (function, reason, type) to locate one. A boxed union read out of a container (`Index`, `FieldGet`, sealed/boxed array field reads) is borrowed. When a function's first analysis leaves a class untaken, the pass re-runs it once with each such read materialised by a `CloneBox` into an owned box of its own, the lowerer's old "own a union read" step (`materialize_union_reads`). A boxed union read of a mutable variable (a `CellGet`, or a `GlobalValGet` of a mutable module slot) is always materialised, since any assignment of the variable frees the box it points at; `rc_elide` removes the clones no such assignment can reach. It runs after `repr::run` and before `rc_elide`, always on (there is no opt-out); `LIN_RC_INSERT_STATS=1` reports taken classes and why the rest were not, `LIN_DUMP_FINAL_IR=<fn>` prints the final IR, and `LIN_RC_INSERT_{ONLY,SKIP,CLASSES,DUMP}` bisect a miscompile to a function and a class. The exact verifier (`LIN_VERIFY_RC=exact`) checks its output.

**When a borrowed view stays valid.** A borrowed read stays valid until a write that may reach its container: an
aliased store, a cell or slot store, a call not proven heap-pure, or an intrinsic given the container at `Inout`/`Own`
or given code to run (`Parallel` and `Race` excepted, and a non-escaping local container is never reached). `rc_insert`,
`rc_elide` and `rc_exact` must all apply this same definition.

**Two freshness predicates.** `box_shell::allocates_fresh_result` answers pointer identity (may the result be the
caller's argument?), for the `*IfDistinct` guards; `result_is_own_reference` answers ownership. They must stay
separate: `StreamReduce` may return its `init` argument, so it is outside the first but inside the second.

### RC elision pass (`rc_elide.rs`)

Removes `Retain(t)`/`Release(t)` pairs that protect nothing: the path between them (followed along the post-dominator chain) contains no interfering instruction. Interference is judged per container: a write interferes only when it may reach `t`'s container (`read_parent`); a call interferes unless its parameter conventions (`Borrow`/`Inout`, threaded across modules) show it cannot take or free `t`; any other `Release` counts as interference, because releasing a parent can free the value the pair protects. Every refcounted representation is a candidate.

---

### Immutability inference (`immut.rs`, PERFORMANCE.md § Immutability inference)

A whole-program analysis, run once every module is lowered and before the pass pipeline (`immutability_facts` in `lin-compile`): which record layouts can no instruction of the program write a field of after construction. The result (`immut::Facts`, on `LinModule::immutable`) is read by the ownership passes, by `redundant_read` and by `copy`.

- **Units.** A *layout* is a physical record form: a packed record keyed by `Codegen::record_layout_key` (the named-descriptor rows, with a nested record spelled by its own key), a sum node type keyed by its root sum, or a map-backed object (tracked, never immutable). A *box* is a dynamic slot: the class of one dynamically typed temp, one boxed union type, or `Dyn`, every dynamic slot in the heap.
- **Flow.** Every def-use edge of every instruction is a flow between two static types. Same key: nothing. Record to record of another key: a copy when it is a `Coerce` the conversion table converts, otherwise the two layouts are aliased. Record into a box: the layout is held by the box (boxing is by pointer). Dynamic temps are linked by directed edges (value, read-out-of, stored-into); a class that is stored into is merged with the classes its value came from. A value that reaches a heap slot of dynamic type, a capture, an indirect call or code the analysis cannot see joins `Dyn`, and everything reachable from a record in `Dyn` is in `Dyn`.
- **Writes.** `FieldSet` / a by-name `IndexSet` on a record or sum type taints that layout and its aliases; a write through a box taints what the box's value can itself be; a user `import foreign` taints everything reachable from its signature. Construction (`MakeObject`, a projecting `Coerce`, destination passing) is not a write.
- **Runtime calls.** A runtime routine never changes a record's layout. One whose parameters are all `Borrow` in the audited tables (`ownership_verify::intrinsic_conventions`, `rc_insert::runtime_symbol_borrows_args`) and that is handed nothing it could run can only move its arguments into its result or into each other; any other is assumed to keep them.

Consumers:

- `rc_insert::immutable_pinned`: a borrowed read out of an immutable record whose own lifetime depends on no other container (a parameter, a literal, an immutable module `val`, a field of such a record) stays valid across any call or store, so it needs no reference of its own. `rc_exact` applies the same rule.
- `redundant_read`: a field read of an immutable, pinned record stays available across calls and stores in its block.
- `copy`: an immutable all-scalar record or sum is held by value (next section).

Flags: `LIN_IMMUT_REPORT=1` lists every layout that is not immutable with the first write that reaches it (reason, module, line, function), and every immutable all-scalar layout. `LIN_NO_IMMUT=1` turns the analysis and its consumers off. `LIN_VERIFY_IMMUT=1` is the run-time verifier (see the safety nets below); only the values `1` and `force` turn it on.

### Copy records (`copy.rs`, PERFORMANCE.md § Copy records)

A record layout the program never writes behaves the same under value and reference semantics, so a temp of it need not be a counted reference to a heap object. `lin_ir::copy` runs once the immutability facts are known, over every module of the program together and before ownership insertion, and gives such temps `Repr::Copy(layout)`: storage private to the function that holds the object's bytes.

- **Eligible layouts.** A packed record (`Layout::PackedStruct`) or sum node (`Layout::SumNode`) that is immutable, holds only fixed-width scalars and `Boolean` (plus a sum's string-literal discriminant), and has at most 8 fields, so at most 8 payload words (`LIN_COPY_MAX_FIELDS`; `benchmarks/micro_copy_width.lin`).
- **Classes.** Temps joined by `Copy` / `Bind` / `Phi` / an identity `Coerce`, and a self tail call's argument with the parameter it becomes, are one value. A class is held by value when every member has one eligible layout and every use only reads it: a field read, a tag test, a conversion that copies the fields out (`escape::coerce_copies_scalar_record`), or an argument of a direct or named call whose parameter is itself held by value in the callee. A class with any other use (stored, captured, boxed, returned, compared, handed to the runtime or an indirect call) stays a heap reference exactly as before, so a value that is going to be kept is never copied into a fresh allocation. The parameter verdicts are a greatest fixed point over the whole program.
- **Definitions.** A record literal builds straight into the storage. Any other definition (an element or field read, a call result, a module value, a capture) keeps defining a heap reference in a fresh temp and a `CopyOut` snapshots it; the reference is used by nothing else, so `rc_insert` never pins it. Codegen fuses an array element read whose result is only snapshotted (and then released) into one read that copies the payload in place and takes no reference, for a sum array, a pointer-backed record array and a `frozen()` inline one alike.
- **Parameters** stay pointers at the ABI and are read in place: the caller keeps the pointee alive, nothing writes it, and the callee never keeps the pointer, so a caller may pass a heap record or its own storage. A self tail call snapshots its by-value arguments (all read before any is written) into storage owned by the parameter slots.
- **Returns.** A function whose every returned value is a packed object of one eligible layout, and which builds what it returns (a record literal, or the result of another such function), also gets a `$copy` entry: the same body with a leading destination parameter into which each `Return` copies its value (`CopyInto`). A call whose result is held by value calls the entry on the result's own storage, so a record built in one function and read in its caller is never allocated. A function that hands back an object that already exists (a module value, a field, an element) keeps returning the pointer, which the caller snapshots. Entries no call uses are dropped.
- **Ownership.** A `Repr::Copy` temp is a scalar to `rc_insert`, `rc_exact`, `rc_verify` and `rc_elide`: it has no class, no count and no cleanup on unwind.
- **Codegen** (`codegen/copy.rs`). The storage is an entry-block alloca shaped like the packed object (immortal header, then payload), so a field read or tag test is the packed one. Every transfer between two such temps copies the payload (each field of a record at its own type, a sum node as words): a phi goes through per-phi staging storage that each predecessor writes before it branches. SROA turns all of it into SSA scalars, with no aggregate phi.

`LIN_COPY_REPORT=1` prints, per function, each value of an eligible layout and whether it is held by value, with the first use that keeps it a reference. `LIN_NO_COPY=1` turns the pass off (`LIN_NO_IMMUT=1` does too).

### Literal unions (`lit_erase.rs`, PERFORMANCE.md § Literal-union erasure)

A union made only of integer literals (`type DayOfWeek = 0 | 1 | ... | 6`) or only of string literals (`type Kind = "num" | "op"`) is held as a plain `Int32` / `String`. `lit_erase::erase_int_lit_unions` rewrites every such type in the typed IR of the entry module and of every import, after type checking and before monomorphization and lowering; nothing downstream sees the union. The `fromJson` target, `is`/`has` pattern types and `Map` key types keep the declared union (validation and the dense integer-key layout depend on it). A read out of a union-typed receiver keeps its union result and is wrapped in an explicit `Coerce` to the erased type. `LIN_NO_LIT_ERASE=1` disables the pass (used for A/B builds and the `literal_unions` tests).

## Stage 5 — LLVM Codegen (`lin-codegen`)

The codegen crate uses [`inkwell`](https://github.com/TheDan64/inkwell) (safe Rust bindings to the LLVM C API) to compile a `LinModule` (the flat IR) to LLVM IR. The entry points are `compile_module_from_ir` (main module) and `compile_import_from_ir` (imports).

### File layout

`codegen.rs` was split into a module tree under `codegen/` (one `impl Codegen` spanning several files, grouped by concern):

| File | Contents |
|------|----------|
| `mod.rs` | `Codegen` struct, `new()`, `compile_module_from_ir`, optimisation/emit, `get_or_declare_fn` |
| `runtime.rs` | `RuntimeFns` — the ~40 process-wide `lin-runtime` `declare`s, built once and held as the `rt` field |
| `builder_ext.rs` | `BuilderExt` — a façade trait over inkwell's `Builder` so call sites read `self.builder.int_add(a, b, "n")` instead of `self.builder.build_int_add(a, b, "n").unwrap()` |
| `types.rs` | `llvm_type`, type tags, flat-scalar tests, int-width coercion |
| `boxing.rs` | box / unbox values, tagged-val alloca |
| `literals.rs` | int / float / string literals |
| `arith.rs` | arithmetic, eq / cmp, binary / unary op dispatch |
| `call.rs` | partial application, closure structs, thunk calls |
| `data.rs` | arrays, objects, strings, index get/set, field get |
| `intrinsics.rs` | `compile_ir_intrinsic` + to-string helpers |
| `match.rs` | is-type, has-pattern, coerce |
| `rc.rs` | `emit_release` |

### Value tracking

Each `LinFunction` is walked block-by-block. A `temp_map: HashMap<Temp, BasicValueEnum>` maps each IR `Temp` to its LLVM value; `Phi` instructions become real LLVM `phi` nodes (back-edge incomings are patched after all blocks are emitted). Block parameters and TCO param-slot loads seed the map at the function entry. A missing temp lookup is a malformed-IR bug and panics with the offending temp rather than silently substituting a default.

### Type mapping

| Lin type | LLVM type |
|----------|-----------|
| `Bool` | `i1` |
| `Int8` / `UInt8` | `i8` |
| `Int16` / `UInt16` | `i16` |
| `Int32` / `UInt32` | `i32` |
| `Int64` / `UInt64` | `i64` |
| `Float32` | `float` |
| `Float64` | `double` |
| `Str` | `ptr` (to heap-allocated `LinString`) |
| `Array(T)` | `ptr` (to heap-allocated `LinArray`) |
| `Object(...)` | `ptr` (to heap-allocated `LinObject`) |
| `Union(...)` / `TypeVar` (AnyVal/any) | `ptr` (to heap-allocated `TaggedVal`) |
| `Function { ... }` | `ptr` (to `{ fn_ptr, env_ptr }` closure pair) |
| `Null` | `i8` (constant `0`) |

### Bindings

The old `TypedExpr`-direct backend kept a per-slot `SlotStorage` map. On the IR path that bookkeeping is gone: the lowering pass has already turned every binding read/write into a `Temp` (immutable values), a `MakeCell`/`CellGet`/`CellSet` heap cell (mutable `var` captured by a closure, shared by reference per spec §27.2), an `EnvCapture` (a value read out of a closure's env), or a `GlobalValGet`/`GlobalValSet` (top-level non-function `val` slots). Codegen just emits the LLVM for each instruction and records results in `temp_map`.

### Functions and closures

Pure (non-capturing) functions are compiled as top-level LLVM functions. Closures are compiled with an implicit first parameter `env_ptr: ptr` that points to a heap-allocated struct containing captured values. At call sites, the callee is called as `callee(env_ptr, args...)`.

For mutual recursion, top-level named functions are forward-declared before their bodies are compiled (matching ADR-024).

Every `alloca` goes in the function's entry block (`entry_block_alloca`). An alloca emitted in a loop body or an inlined body allocates stack on every iteration and overflows long loops; this has happened more than once.

### Tail-call optimisation

The checker marks direct self-recursive tail calls, and the lowering pass emits a `TailCall { args }` terminator for them. When a function contains any `TailCall`, codegen allocates one alloca per parameter in the entry block, stores the incoming params, and creates a `tco_loop` header that loads the params back into temps. `TailCall` lowers to: evaluate the arg temps → store into the param allocas → branch to the header. No trampoline is needed. The checker decides by name, so lowering jumps only when the callee is the function being lowered; a call of an overload or of another specialisation of the same generic is an ordinary call. Mutual TCO is not implemented (PERFORMANCE.md § Tail calls).

Ownership across the back-edge follows `rc_insert`'s protocol and nothing else. Only the slots in `LinFunction::tco_exact_slots` (parameters whose class the pass takes) get a `tco_owns` flag. At a `TailCall`, a passed-through parameter is skipped. For any other owned slot the old value is released if the flag says the loop owns it, the new value is stored, and the flag is set to whether the argument is listed in `TailCall::fresh` (it carries its own +1). At loop exit an owned slot is released. A slot outside `tco_exact_slots` (a scalar, an immortal value) has no TCO ownership. The pre-PERFORMANCE.md § Ownership insertion heuristic, with its entry-pointer and new-pointer alias guards for slots the pass did not take, is gone.

### Union types and tagged dispatch

Values of union type (`Union(...)`) are boxed into a heap-allocated `TaggedVal`:

```c
struct TaggedVal {
    uint8_t tag;    // 0=null 1=bool 2=int32 3=int64 4=float32 5=float64
                    // 6=str 7=object 8=array 9=function
                    // 10=uint8 11=int8 12=uint16 13=int16
    uint8_t pad[7];
    uint64_t payload;  // integer/float value, or pointer
};
```

The struct is exactly 16 bytes with `tag` at offset 0 and `payload` at offset 8 — a layout codegen and several hot paths hard-code (a tagged array's `LinArrayElem` is byte-identical, so 16 bytes are `memcpy`'d between them). The runtime pins this with a compile-time `assert!`.

`match` over a union type emits an LLVM `switch i8 %tag` (O(1) jump table) rather than a chain of `icmp`/`br` pairs.

### Fault locations

`Codegen::fault_loc_arg` turns the span of the instruction being compiled (`BasicBlock::instr_spans`) into a static `path:line:col` `LinString` constant. It is passed only to cold fault calls: `lin_panic(msg, loc)` (division/modulo by zero, destructuring a non-array, non-exhaustive match) and `lin_flat_array_oob_at(arr, idx, loc)` (the out-of-line block of an inline bounds check). `runtime_fault_at` prefixes the message with the location, so a fault caught at an async boundary keeps it in the resulting `Error`. The hot path takes no extra argument, and `loc` is null (message unprefixed) for modules whose source is not tracked (stdlib) and for faults raised inside the runtime's general accessors (`lin_array_get`, record/sum field accessors, ...).

### Static numeric arrays (`static_array.rs`)

`lin_ir::static_array::analyze` runs on the entry module after the pass pipeline and returns the module-level array literals of flat scalars that nothing resizes, reassigns or lets escape. A `val` qualifies when its literal has no spread and at most 4096 elements, one `GlobalValSet` in the initialiser's straight-line code stores it, and every use of it (through `Copy` / `Bind` / `Phi`) is an `Index` or `IndexSet` with the array as the object, a `length`, a `Retain` / `Release`, or an argument of a direct call (or the self tail call) whose parameter is itself used only so (`element_only_params`, a greatest fixed point over the module's functions). `LIN_STATIC_ARRAY_REPORT=1` prints the verdict and first rejecting use per array; `LIN_NO_STATIC_ARRAY=1` disables the pass.

Codegen (`codegen/data/const_data.rs`, `static_array_storage`) emits a constant immortal `LinArray` header, with the array's length and capacity and a pointer to a private mutable `[N x T]` global, per chosen slot. The `MakeArray` of the literal stores its elements into the buffer and yields the header; `GlobalValGet` of the slot is the header itself and `GlobalValSet` emits nothing. The array keeps the `LinArray` ABI, so runtime calls that read it still work, and retain/release see the immortal count. LLVM folds the header's length and data pointer, so bounds checks fold and distinct static arrays do not alias.

### Constant-trip tail loops (`unroll_hint.rs`)

`lin_ir::unroll_hint::constant_trip_tail_loops` names the small self-tail-recursive functions that are inlined and fully unrolled: at most 160 IR instructions, an integer counter parameter compared with a constant and only passed on unchanged or advanced by a constant, and at most three call sites that each pass a constant within 16 of that bound; plus thin driver functions (at most 24 instructions, no loop) that only call such functions. Codegen marks them `alwaysinline` and puts `!llvm.loop` `llvm.loop.unroll.full` on the tail-call back edge (`mark_loop_unroll_full`). Entry module only; `LIN_NO_UNROLL_HINT=1` disables it.

### Unboxed scalar arrays

When the element type of an array is a known concrete scalar (any of `Int8`/`UInt8`, `Int16`/`UInt16`, `Int32`/`UInt32`, `Int64`/`UInt64`, `Float32`, `Float64` — see `is_flat_scalar`), the codegen emits flat (unboxed) array operations keyed on a width/signedness suffix:

| Scalar type | Alloc | Push | Get |
|-------------|-------|------|-----|
| `i32` / `u32` | `lin_flat_array_alloc_i32` | `lin_flat_array_push_i32` | `lin_flat_array_get_i32` |
| `i64` / `u64` | `lin_flat_array_alloc_i64` | `lin_flat_array_push_i64` | `lin_flat_array_get_i64` |
| `f32` | `lin_flat_array_alloc_f32` | `lin_flat_array_push_f32` | `lin_flat_array_get_f32` |
| `f64` | `lin_flat_array_alloc_f64` | `lin_flat_array_push_f64` | `lin_flat_array_get_f64` |

(8- and 16-bit scalars use the analogous narrower variants.) Flat arrays store raw scalars (1–8 bytes per element) instead of `LinArrayElem` tagged unions (16 bytes each), giving a 5–10× improvement in numeric array access.

`Boolean[]` is flat too where typed code made it, one byte a value (`elem_tag` `TAG_BOOL`), but its static type does not fix the form: a list that began as parsed or `AnyVal` data is tagged and is not converted when typed. Generated code therefore tests `elem_tag` when it reads, writes or pushes a flag (`bool_array_get`, `bool_array_set`, `bool_array_push`), and every runtime operation takes either form. `Boolean` is not a `FlatElemKind`. A flat list keeps the element shape it was given when viewed as `AnyVal`, for one case: an empty one, asked whether it is another list type, becomes a tagged list (`narrow::untype_empty_flags`). That happens only inside runtime calls, so compiled code reads the header again afterwards. A module-level list that another thread reads changes before the thread starts (`lin_mark_thread_visible`, bit `0x80` of the kind for a value holding no other list a test could change), so no two threads do it at once. A store into a tagged list of flags goes through `lin_array_set` or `lin_flag_slot_set`; the second carries the slot TBAA tag, as it writes no tag, data pointer, length or capacity, and checks that.

---

## Stage 6 — Runtime Library (`lin-runtime`)

A small static library (`liblin_runtime.a`) linked into every compiled binary. Written in Rust and compiled to a `staticlib` crate target.

### Memory model

Heap values use **reference counting**. The refcount is stored as the first `u32` field of every heap struct. `lin_alloc(size)` is a thin wrapper over `malloc`. `lin_rc_retain` / `lin_rc_release` adjust the count.

Strings, arrays, and objects each have type-specific `*_release` functions that decrement the refcount, free the struct if zero, and recursively release nested values. Each `*_release` carries a debug-only `debug_assert!(refcount > 0)` underflow guard so a double-release shows up as a diagnosable panic under debug/ASan builds (no release-build cost).

**Cached scalar boxes.** Boxing a scalar (`lin_box_int32`/`_int64`/`_bool`) is on the hot path of every map/filter/reduce callback. Small integers (`[-128, 65536)`) and booleans are pre-allocated as immutable `static` `TaggedVal`s; `lin_box_*` returns a pointer into that table instead of calling the allocator, and `lin_tagged_release` skips any pointer that lies inside the table (CPython-style interning). This eliminates roughly one `malloc` per element in numeric pipelines.

### Data structures

**`LinString`** (`string.rs`):
```c
struct LinString {
    uint32_t refcount;
    uint32_t len;       // byte length (UTF-8)
    uint8_t  data[];    // inline UTF-8 bytes (no null terminator)
};
```

**`LinArray`** (`array.rs`):
```c
struct LinArray {
    uint32_t refcount;
    uint32_t _pad;
    uint64_t len;
    uint64_t cap;
    LinArrayElem *data;  // pointer to element storage
};
// Tagged element (default — used when element type is not a flat scalar):
struct LinArrayElem {
    uint8_t  tag;
    uint8_t  pad[7];
    uint64_t payload;   // value or pointer
};
// Flat scalar arrays reuse LinArray with data pointing to raw T[] instead.
```

**`LinObject`** (`object.rs`):
```c
struct LinObject {
    uint32_t refcount;
    uint32_t len;
    uint32_t cap;
    uint32_t _pad;
    LinObjectEntry *entries;  // insertion-ordered; lookup is a linear key-equality scan
};
```

**`TaggedVal`** (`tagged.rs`):
```c
struct TaggedVal {
    uint8_t  tag;
    uint8_t  pad[7];
    uint64_t payload;
};
```

### C-ABI surface (selected)

All functions use the C calling convention (`extern "C"`).

**I/O**
```
lin_print(s: *LinString) -> void
lin_panic(msg: *LinString, file_id: i32, offset: i32) -> void  (noreturn)
```

**Strings**
```
lin_string_from_bytes(data: *u8, len: u32) -> *LinString
lin_string_concat(a, b: *LinString) -> *LinString
lin_string_length(s: *LinString) -> i32        // codepoint count
lin_string_byte_length(s: *LinString) -> i32   // UTF-8 byte count, O(1)
lin_string_eq(a, b: *LinString) -> bool
lin_string_release(s: *mut LinString) -> void
lin_string_slice(s, start, end) -> *LinString      // codepoint indices
lin_string_byte_slice(s, start, end) -> *LinString // byte offsets
lin_string_char_at(s, i) -> *LinString
lin_string_trim / to_upper / to_lower / index_of / contains
lin_string_starts_with / ends_with / replace / repeat / split / join
lin_int_to_string(n: i64) -> *LinString
lin_float_to_string(f: f64) -> *LinString
lin_bool_to_string(b: bool) -> *LinString
lin_null_to_string() -> *LinString
lin_tagged_to_string(tv: *TaggedVal) -> *LinString
```

**Arrays**
```
lin_array_alloc(cap: u64) -> *LinArray
lin_array_push(arr, elem_ptr, tag) -> void
lin_array_get(arr, idx: i64) -> *LinArrayElem
lin_array_length(arr) -> i64
lin_array_release(arr: *mut LinArray) -> void
-- flat scalar variants for i32, i64, f32, f64:
lin_flat_array_alloc_{i32,i64,f32,f64}(cap: u64) -> *LinArray
lin_flat_array_push_{i32,i64,f32,f64}(arr, val) -> void
lin_flat_array_get_{i32,i64,f32,f64}(arr, idx: i64) -> T
lin_flat_array_free_{i32,i64,f32,f64}(arr: *mut LinArray) -> void
```

**Objects**
```
lin_object_alloc(initial_cap: u32) -> *LinObject
lin_object_set(obj, key: *LinString, val: *TaggedVal) -> void
lin_object_get(obj, key: *LinString) -> *TaggedVal (null if missing)
lin_object_has(obj, key: *LinString) -> u8
lin_object_eq(a, b: *LinObject) -> u8
lin_object_release(obj: *mut LinObject) -> void
```

**Tagged unions**
```
lin_box_null() -> *u8
lin_box_bool(v: u8) -> *u8
lin_box_int32(v: i32) -> *u8
lin_box_int64(v: i64) -> *u8
lin_box_float64(v: f64) -> *u8
lin_box_str/object/array/function(p: *u8) -> *u8
lin_get_tag(p: *u8) -> u8
lin_unbox_int32/int64/float64/bool/ptr(p: *u8) -> T
lin_tagged_release(p: *mut u8) -> void
```

**Numbers**
```
lin_parse_int32(s: *LinString) -> i32
lin_parse_float64(s: *LinString) -> f64
lin_to_int32(v: f64) -> i32
lin_to_float64(v: i32) -> f64
lin_is_int32(s: *LinString) -> bool
```

**Memory**
```
lin_alloc(size: usize) -> *u8
lin_rc_retain(ptr: *u32) -> void
lin_rc_release(ptr: *u32, size: usize, align: usize) -> void
```

---

## Stage 7 — Linking

After codegen emits its object file, or files (§ Parallel object emission), `lin-compile` links with the runtime into a standalone native binary, via one of two paths (§ Bundled linker, `crates/lin-compile/src/toolchain.rs`):

- **Bundled toolchain (Linux)** — when a `toolchain/` directory sits next to the `lin` executable (or `LIN_TOOLCHAIN_DIR` names one) and `lin` was built with the `embedded-lld` feature, LLD's ELF driver — linked into `lin` itself, from the same LLVM 22 used for codegen — runs as `lin __lin-lld …` and links the object with the toolchain's musl `liblin_runtime.a`, musl `libc.a`, `libunwind.a` and crt objects into a fully static executable. No system C compiler or linker is involved. The toolchain's `STAMP` must equal `lin __toolchain-stamp` (Lin version + runtime source hash) or it is not used. Release builds ship this toolchain; `scripts/build-toolchain.sh` assembles it.
- **System `cc`** — otherwise (always on macOS; on Linux for `import foreign` programs, coverage/PGO builds, an explicit `LIN_RUNTIME_LIB`, or `LIN_LINKER=system`), `lin-compile` invokes `cc` to link with the host `liblin_runtime.a`, found next to the executable or by searching the standard cargo target directories (`target/debug/`, `target/release/`, etc.).

`LIN_LINKER=bundled|system|auto` (default `auto`) overrides the choice.

On Linux, a `cc` (or `clang`) link under `auto` uses lld when one is installed: `ld.lld` on `PATH`, else `/usr/lib/llvm-22/bin/ld.lld`, passed as `-fuse-ld=lld`. It links several times faster than GNU ld. If that link fails, the same command is run again without it, so a program the system linker can link still links and any error shown is the system linker's. `LIN_LINKER=system` and `LIN_SANITIZE=address` leave the command as it is; `LIN_LINK_VERBOSE=1` prints each command run. A binary linked by lld is about 10% larger than by GNU ld once stripped (about 0.3 MB; 0.7 MB unstripped), as with the bundled lld: lld keeps the `.gcc_except_table` entries of runtime functions that `--gc-sections` removes. `.text` is slightly smaller, and the tables are read only while something unwinds.

### `LIN_SANITIZE=address` (AddressSanitizer for generated code)

Setting `LIN_SANITIZE=address` makes `lin build` instrument the **generated** code: every defined LLVM function gets the `sanitize_address` attribute, LLVM's `asan` pass runs over the module (after the optimisation pipeline), and the link goes through `clang` with `-fsanitize=address` (system-linker path). Combine it with an ASan-instrumented runtime built **without mimalloc**, so heap operations go through ASan's allocator and a use-after-free in a compiled Lin program is reported as an ASan error rather than silently reusing mimalloc memory:

```bash
scripts/build-asan-runtime.sh          # nightly; -> target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a
cargo build -p lin
LIN_SANITIZE=address ASAN_OPTIONS=detect_leaks=0 cargo test -p lin --test integration --no-fail-fast
```

The same script builds the shared-refcount flavour (`liblin_runtime_shared.a`) next to it, which `lin build` links in place of `liblin_runtime.a` for a program that spawns threads (see below). `find_runtime_lib` picks that archive automatically in this mode, searching the current directory, the repo root derived from the running executable (`<root>/target/debug/lin`), and `CARGO_MANIFEST_DIR`; `LIN_ASAN_RUNTIME_LIB=<path>` overrides the search. An explicit `LIN_RUNTIME_LIB` still wins (an error if it points at a missing file), and if no ASan runtime is found the build **fails** (naming the paths tried and pointing at `scripts/build-asan-runtime.sh`) instead of silently linking the uninstrumented mimalloc runtime, so out-of-repo ASan runs cannot report a false clean. The integration harness skips its stripped-runtime override and lifts the `ulimit -v` caps (ASan reserves terabytes of shadow address space) when `LIN_SANITIZE` is set. Needs `clang-22` and `libclang-rt-22-dev`. CI's "ASan" job runs the integration suite this way.

Files written beside the output are named by adding to its whole name, so `-o x.a` and `-o x.b` share none. The object file is `<output>.<pid>.<n>.o` (`…<n>.o.<part>.o` for each part of several) and is removed however the build ends; a `--debug` build keeps it, as `<output>.o`. `LIN_EMIT_IR=1` writes the LLVM IR to `<output>.ll` before linking.

---

## Compilation pipeline entry points

| Command | Entry |
|---------|-------|
| `lin build file.lin [-o out]` | `lin_compile::compile(&CompileOptions)` |
| `lin check file.lin` | `lin_check::Checker::check_module` |
| `lin test [dir]` | `lin` — runs `*.test.lin` fixtures via `lin build` |

`CompileOptions`:
```rust
pub struct CompileOptions {
    pub source_path: PathBuf,
    pub output_path: PathBuf,
    pub emit_ir: bool,    // set by LIN_EMIT_IR=1
    pub optimize: bool,   // cleared by LIN_NO_OPT=1
}
```

---

## Extending the compiler

### Adding a new type

1. Add a variant to `Type` in `lin-check/src/types.rs`.
2. Add the `Display` arm and serde derives (already derived).
3. Handle it in `resolve.rs` (surface `TypeExpr` → `Type`), `compat.rs` (compatibility), `widen.rs` (numeric widening if applicable), and `checker/expr.rs` (infer/check).
4. Add the LLVM type mapping in `codegen/types.rs`:`llvm_type()`.
5. Add runtime support in `lin-runtime` if heap allocation is needed.

### Adding a new intrinsic

1. Register the name and arity in `lin-check/src/checker/intrinsics.rs`:`register_intrinsics()`.
2. Map its name to an `Intrinsic` variant in `lin-ir/src/lower.rs`:`lower_intrinsic_call` (adding the variant to `lin-ir/src/ir.rs` if new).
3. Add a `compile_ir_intrinsic` arm in `lin-codegen/src/codegen/intrinsics.rs`.
4. If it needs a new runtime function: add it to the appropriate `lin-runtime/src/*.rs` module, declare it in `RuntimeFns::new()` (`codegen/runtime.rs`), and call it via `self.rt.<name>`.

### Adding a new IR instruction

1. Add the variant to `Instruction` in `lin-ir/src/ir.rs`.
2. Add arms in `liveness.rs`:`instr_use_def()` (return the correct `(uses, defs)`).
3. Handle it in `rc_elide.rs` if it could alias a refcounted value.
4. Emit it in `lower.rs`, and add a codegen arm in the relevant `codegen/*.rs` file (the instruction-dispatch loop is in `codegen/mod.rs`:`compile_module_from_ir`).

## Representation-bug safety nets

Three tools exist to catch the representation/ownership bug class (a value changing physical form at a boundary, with one side getting the conversion or the ownership wrong):

- **Boundary fuzzer** (`crates/lin/tests/boundary_fuzz.rs`). Generates programs that push a value of a random type through a random chain of identity crossings (call, generic call, closure, array/map/record store-and-read, `var`, captured `var`, `if` merge, self tail call, `map`/`filter`/`reduce`) and checks: (1) the output equals the chain-free program's, (3) `LIN_NO_OPT=1` prints the same, (4) the chain builds under `LIN_VERIFY_RC=strict` (run the suite with `LIN_SANITIZE=address` for ASan), (5) the per-repetition growth of live allocations (the same binary run with 1 and 4 repetitions, so one-time lazy initialisation cancels) equals the chain-free program's, (6) writing through the result is visible through the original. `cargo test -p lin --test boundary_fuzz` is the fixed-seed smoke run (also in CI); `scripts/fuzz-boundaries.sh [count] [start]` is the long run. Pairs known to be broken on master are listed in `KNOWN_LEAKS` (now empty: #290 and #292 are fixed, PERFORMANCE.md § Captured var cells and § Exact ownership verifier) / `KNOWN_CRASHES` (the #289/#291 copy-semantics pairs) at the top of the test and are skipped; shrink those tables as they are fixed.
- **List-chain fuzzer** (`scripts/fuzz_lists.py`). Generates chains over lists, maps and strings (a source, 1-4 steps, an ending) whose callbacks nest further chains, return closures, write variables, lists and records, print and fault. Each program is built optimised, with `LIN_NO_OPT=1`, by a released compiler (`--ref`; skipped where behaviour has changed on purpose) and in a split form that binds every step to its own `val`, so nothing fuses; output and exit status must agree. `--seed`, `--start` and `--count` pick the programs, `--asan` builds them with AddressSanitizer, and failing programs are written to `--out` and shrunk. Run by hand, not in CI.
- **Value fuzzer** (`scripts/fuzz_values.py`). The same, with a Python model of each program as the oracle, as Python objects share by reference as Lin records do. `--family share` holds records while the lists, maps, tuples and fields that reach them are written; `union` writes containers inside recursive unions after narrowing them and tests `is`/`has`; `anyval` gives right and wrong shapes to generics, conversions, orderings and library functions, where only the right answer or a fault naming `AnyVal` is accepted; `shape` builds recursive unions whose members differ in field types and size and checks that printing, `toJson`, `==`, `AnyVal`, `match`, field reads and a worker copy all agree. `effects` chains list steps whose callbacks, given in every way a function can be, print, count, reassign and write lists and records, and names intermediate lists or not; state also lives in an imported module, written through its functions by name, lambda, partial application or a third module; a list is never grown while a step walks it, which the specification does not define. `writes` passes records, lists and maps through holders (fields, containers, unions, `AnyVal`, functions, another module, `fromJson`) and writes through the names that come out: every holder must see each write except where the specification documents a copy, and programs reaching an open issue are counted and not run. `proof` tests a value against a type that is a member of its union, or narrower, wider or overlapping, in every form that narrows, drops the reads and writes the checker refuses, and fails a branch that reads at a type the value does not have or loses a write. `--ref` marks failures a released compiler does not share.
- **Borrowed-value programs** (`scripts/fuzz_borrows.py`). Not random: every way of holding and reading a value out of a container crossed with every way of dropping what holds it (a store above it in an arm, loop body, closure or callee, a removing method, a release in an arm), and forms which pass the value on, bind it in a pattern, carry it round a loop or read it in a thunk. `--asan-runtime` and `--exact` choose the checks, `--count`/`--seed` a sample and `--only` a part; all of them take about two CPU-hours with both. Run by hand, not in CI.
- **Leak-count oracle** (`lin-runtime` feature `leak-count`, `scripts/build-leakcount-runtime.sh`). A counting global allocator that prints `LEAK_COUNT: live_allocs=N live_bytes=M` to stderr at exit. Absolute numbers include whatever the runtime and program-lifetime globals keep on purpose, so compare two runs; `LIN_RUNTIME_LIB=target/leakcount-runtime/debug/liblin_runtime.a lin build ...` selects it. The script also builds `liblin_runtime_shared.a` beside it (the shared-refcount flavour), and one stamp covers both. The archive carries a `.stamp` (hash of the `crates/lin-runtime` and `crates/lin-runtime-shared` sources + the script's cargo flags; `scripts/build-leakcount-runtime.sh --stamp` prints the current one); the integration tests (`crates/lin/tests/common/leak_runtime.rs`) rebuild it once, under a file lock, when the stamp is missing or stale (#700). The ASan runtime is not stamped.
- **Type classification** (`lin_check::classify`, stage 1). `classify(&Type) -> TypeClass` is the single place that decides what kind of runtime value a static type is (scalar, heap pointer, nullable record, nullable sum, sum, named-nullable, boxed). The predicates the lowerer, the ownership passes and codegen used to hand-write (`is_union_ty`, `Codegen::is_union_type`, `is_union_owning_ty`, `is_union_clonebox_ty`, `is_concrete_rc_ty`, `is_rc_type`, `ty_is_concrete_rc`, `needs_owning`, `is_packed_child_ty`, `is_heap_ty`, `needs_owning_conv`, `is_named_nullable_union`) are one-line queries on it. Their historical differences are kept as explicitly named query variants on `TypeClass` (documented there). The frozen copies of the old bodies and the `LIN_CLASSIFY_DRIFT` gate that compared them (zero disagreements over the corpus for the whole of stages 1-7) were deleted in stage 8.
- **Conversion table** (`lower/conv.rs`, stage 5 step 1, PERFORMANCE.md § Conversion table). `conv::plan(from, to) -> Option<ConvKind>` names every representation-changing crossing the lowerer recognises; the old `*_repr_differs` predicates are queries on it. (the frozen pre-stage-5 predicates it was once drift-checked against were deleted in stage 8;) `LIN_CONV_TRACE=1` prints one line per query and per emitted `Coerce` (aggregate with `sort | uniq -c` for the matrix a corpus exercises). Step 2 (PERFORMANCE.md § Conversion table): `Box`/`Unbox` are separate kinds, `conv::convert` also states the result's `Ownership` (cross-checked against the lowerer's registrations), and the codegen `Coerce` handler executes the scalar kinds from the table and checks that identity crossings stay identities (`LIN_CONV_DRIFT`).
- **Repr-aware conversions** (`conv::repr_conversions`, stage 5 step 3, PERFORMANCE.md § Conversion table). The ordered list of conversions that depend on the source temp's repr; codegen's `compile_ir_coerce_with_repr` walks it. `conv::convert(..).result` is also the ownership authority for a conversion's result (`coerce_to_slot_type_owning_bind` registers any `Fresh` result).
- **Declared-repr checker** (`repr::declared_violations`, stage 4, PERFORMANCE.md § Declared representations). Each temp's repr is declared by its producer; the carry-class join may only fill in inherited temps. The checker (a `debug_assert` in `repr::run`, so every debug-binary run enforces it) fails on any producer whose declaration the join changed (one exemption: phis over scalars of different widths). `LIN_REPR_DRIFT=1` prints where the resolved repr differs from the producer declaration or from `type_seed(static type)`: the work list for stage 5. A closure self-tail-call's args map to `LinFunction::user_params()` (no env pointer), not `params`.
- **Tagged record slots** (stage 7, ADR-025). Every named record is a packed struct: a field that is not a scalar or a pointer slot (`Scalar | Null`, `String | Null`, `T[] | Null`, any other union, `AnyVal`, a function, an opaque handle, an anonymous nested record) is a 16-byte inline `TaggedVal` (`Type::is_sealed_tagged_field`, `KIND_TAGGED`/`NKIND_TAGGED`). A read is `FieldGet` returning the slot's address (a borrowed `TaggedVal*`) that the lowerer owns like any union read (`own_tagged_field_read`: `CloneBox` / `Retain` / fresh projection), a write is `lin_tagged_slot_set`, or an inline tag and payload store (retain new, then `lin_tagged_payload_release` of a heap old payload) for a concrete scalar, string, array or map. A type that mentions a generic type variable or a `Named` cycle-breaker is not eligible, so such a record stays boxed until it is specialised. The sum-node variant gate keeps the pre-stage-7 predicate `is_sealed_field_legacy`. `benchmarks/record_nullable_fields.lin` is the micro benchmark (a hash lookup per field read before, a constant-offset load now).
- **Record slot classifier** (`Codegen::field_slot`, stage 8 step 1, PERFORMANCE.md § Slot classifier). The one place that decides which physical slot a record field type occupies (`Scalar`, `Ptr(Str | Array | Map | Sealed | SumNode)`, `Tagged`). Heap and named descriptor kinds, slot sizes and every codegen field dispatch are queries on it, so a new slot class is a compile error at each exhaustive `match` instead of a missed `if`.
- **Immutability verifier** (`LIN_VERIFY_IMMUT=1`, PERFORMANCE.md § Immutability inference). The build sets a flag in the named descriptor of every record layout (and in the variant table of every sum) the analysis found immutable; every field write (the inline store of `compile_ir_field_set`, `lin_record_set_field`, `lin_sumnode_set_field`) tests the written object's flag and aborts with `IMMUT VIOLATION: write to a field of ...`. A descriptor travels with its object through every copy and thread transfer, so the check does not depend on where the object was allocated. `LIN_IMMUT_LOG=<file>` also records each violation; `LIN_VERIFY_IMMUT=force` claims every layout immutable, to prove the check fires. Off by default: a normal build emits no check and the flags are zero. `crates/lin/tests/immutability.rs` runs the flow-rule programs under it.
- **Record layout verifier** (`LIN_VERIFY_LAYOUT=1`). Every static field read or write of a packed record, and every static element read of a record list, first checks at run time that the value's named descriptor places the fields where the code expects them, and aborts with `LAYOUT VIOLATION` otherwise. It finds a value that reached a slot of another record type without a conversion. Off by default.
- **Sum-array form** (`lin_ir::array_form`, `LIN_VERIFY_ARRAY_FORM=1`, #883). An `S[]` over a sum type usually holds packed nodes of `S`, but not always: an array from a checked `AnyVal` unbox, `await`, a `Shared`, `groupBy` or `entries` holds its elements as maps, and a write through a dynamically typed alias can store a map into any array. So an element read tests the slot's form (tagged array, `TAG_SUMNODE`, non-null node, the sum's descriptor) and falls back to a general runtime read. `array_form::trusted_sum_reads` finds the reads that need neither. An array qualifies when every definition is a conforming producer and every use is harmless. Producers: an array literal (no spread) whose elements the literal stores as packed nodes, an `ArrayAlloc` that is only grown by `Push` of a packed node (or a boxed value of the same sum, which the push projects to a node), a copy of a module slot assigned exactly once (immutable) from such an array, and a parameter of a function that only does harmless things with it. Harmless uses: an element read, `Length`, a conforming `Push`, refcount instructions, a copy, the one store into its slot, and passing it as an argument to a function in the same module whose parameter is itself harmless (a fixpoint over the module). Everything else (returned, captured, coerced, stored in a container, an element write, a call through a closure or to another module, a phi, a mutable binding) makes the array and every slot or parameter it flows into untrusted. A parameter is never itself read unchecked: only arrays whose producer is visible are. A module's slots are reached only by its own `GlobalValGet` / `GlobalValSet` (an exported value goes through a wrapper function, whose `Return` disqualifies it), so the module's IR is the whole story. Such a read is a null test, a bounds test and two loads, with no call, which also lets LLVM hoist the array and its header out of a dispatch loop. With `LIN_VERIFY_ARRAY_FORM=1` the checks are compiled back in: a trusted read that misses aborts (`TRUSTED READ MISSED`), and when `LIN_VERIFY_ARRAY_FORM_LOG=<file>` is set at run time every other read that takes the general path is recorded there (a survey of which arrays arrive in map form). Run the integration suite, `lin test stdlib/ examples/`, RAPTOR and the benchmarks under it after widening the rule.
- **Static `is` verifier** (`LIN_VERIFY_STATIC_IS=1`, #882). An object pattern whose outcome the scrutinee's static union type decides (`HasDesc::by_type`: every object member of the union declares the pattern's fields as non-nullable and its string discriminants as literal types, and no other member is an object at run time; `is Error` on `Int64 | Error` or `String | Error`) compiles to the object tag test alone. With the variable set, the structural probe is compiled beside the tag test and the program aborts (`LIN_VERIFY_STATIC_IS: ...`) when the two disagree, which would mean a value entered a union without satisfying its static type (a checked `AnyVal` unbox, `fromJson`, a runtime or foreign function). Run the integration suite, `lin test stdlib/ examples/` and RAPTOR under it after changing any way a value enters a union. `Error` stays open and structural; the fold comes from the static type, not from sealing.
- **Frozen-write verifier** (`LIN_VERIFY_FROZEN=1`, PERFORMANCE.md). A store which `lin_ir::frozen_flow` found could never reach a frozen value has no check. This keeps the check there, and aborts with `frozen-write analysis bug` if it fires. Run the integration suite and `lin test stdlib/ examples/` under it after changing the analysis, adding an instruction or intrinsic it models, or adding a way to make or move a value.

- **Exact ownership verifier** (`lin_ir::rc_exact`, stage 6 step 3, PERFORMANCE.md § Exact ownership verifier). `LIN_VERIFY_RC=exact` (report and fail) or `exact-report` (report only) counts, per temp and per path, the references the function holds, from the conversion table's ownership rows, the intrinsic convention table and the conventions codegen applies internally, and reports a leak, a release or consume of a reference it does not hold, a use after the last release, and a count that differs across a merge; a `Return` is checked against the held count, so the callee/caller convention is checked on both sides of every call. A borrowed read with no reference of its own is followed through every container it was read from to one that has its own, and reported when an instruction may change the first of them, or replace a container in or release one further out, while the read is still needed (a push or a number's store further out replaces nothing). `LIN_VERIFY_RC_DUMP=<fn>` dumps the function, `LIN_RC_EXACT_TRACE=<fn>` the per-block states, `LIN_VERIFY_RC_COVERAGE=1` the share of refcounted temps modelled. Findings that are triaged but not fixed live in `rc_exact::KNOWN_FINDINGS`. Sum nodes are not modelled yet (the unwind cleanup counts them separately, `lin_ir::sum_unwind`, MEMORY_MANAGEMENT.md § Catchable faults).
- **Full-IR comparison** (`scripts/ir_compare.py BASE_LIN NEW_LIN`). The gate for refactor stages ("byte-identical LLVM IR on the benchmark corpus"): builds every benchmark with both binaries, with and without `LIN_NO_OPT`, and compares the complete IR. It canonicalises definition order (two builds with the same binary already differ in the order of globals and functions) and, unless `--strict-names` is given, the module tags and content hashes that declaration identity (§ Declaration identity) embeds in descriptor/projector symbol names.
- **Benchmark IR snapshot gate** (`scripts/ir_snapshot.py`, snapshots in `benchmarks/ir-snapshots/`). Per benchmark function, the number of `@lin_*` runtime call sites at `LIN_NO_OPT=1`. `--check` (CI) fails when a count rises; `--update` rewrites the snapshots in the PR that changes them. This catches boxing/allocation/RC/hash-lookup regressions that timing noise on a shared machine hides.

## Build cache

`lin build`, `lin run` and `lin test` keep each linked binary in `.lin-cache/build/` beside the source and, when nothing it was made from has changed, copy it out instead of building (`lin-compile/src/build_cache.rs`). It changes no generated code, and it gains nothing after an edit.

The entry is found by a key over:

- the compiler: its build fingerprint (which covers the embedded stdlib) and the size and modification time of the `lin` executable;
- the source path as given and as resolved, the working directory, and whether the build optimises;
- the `LIN_*` variables that only choose what is built (`KEYED_VARS`), and the linker's own variables such as `PATH`;
- the runtime archives, the bundled toolchain's files and the system `cc`, `clang` and `ld`, by size and modification time;
- the host CPU name and features.

The entry then records every source file read, by the path each import was written as, the file that led to, and a hash of its content; all must be unchanged. The output path is not part of the key: it does not change the bytes of the binary, and `lin run` and `lin test` use a new one each time. The output is always written again, as a copy renamed into place, so a binary that was since changed or deleted is replaced.

A build is never reused or kept when doubt is possible: any other `LIN_*` variable (they ask for reports, verifiers or different passes), `--debug`, `--emit-ir`, coverage, PGO, a program with `import foreign` libraries, or a build that printed a warning. A damaged or missing entry is a normal build. Each folder holds 200 MB at most, oldest out.

`LIN_BUILD_CACHE=0` turns it off and `LIN_BUILD_CACHE=trace` says on stderr whether a build was reused. The integration tests run with it off.

### Where the time of a full build goes

Measured with a release compiler (2026-12-24), hello world, `examples/report`, the interp and RAPTOR benchmarks: LLVM O2 is 33-39% of the compiler's own instructions for the last three and machine code emission 31-43%; parsing, checking, lowering and the LinIR passes make up the rest. GNU ld adds about 1.2G instructions to every build, which is nearly all of a hello world's; the bundled lld does not.

Object emission runs on several threads for a module of any size (§ Parallel object emission). The front end, lowering and the LLVM passes are on one.

Converting a boxed value to a record type has one function per record layout (`__lin_convert_N`). The test for a record already of that layout stays inline; the function reads the value by name or out of its map and builds the record. It borrows the value and returns a +1. The functions are `noinline`, and a layout holding a sum is converted inline, because the sum projector's unwind cleanup belongs to a Lin function's frame.

## Parallel object emission

On Linux, `lin build` and `lin run` emit a large module as up to 6 objects, one thread each (`lin-codegen/src/codegen/split_emit.rs`). The module is optimised whole first, so inlining is unaffected.

- **Partition.** One object for every 1,500 instructions of the optimised module, at most 6, each a contiguous run of functions in module order. Linked in order, the code lies as one object would lay it. The count depends on the module only, so the number of cores does not change the binary; it only sets how many threads work.
- **Sharing.** Internal and private symbols get the suffix `.lin_local` (no C or runtime symbol has a `.`) and become hidden externals, which the linker makes local again. Every global gets the alignment it would be emitted with. The module goes to bitcode; each thread reads it into its own context and drops the bodies it does not emit. Data is emitted by the first object; the others hold it `available_externally`, so that they fold the same constants.
- **Not quite one object.** A few functions can differ in register choice (the bitcode round trip does not keep use-list order). `--gc-sections` works on whole `.text` sections, so a part that nothing refers to is dropped with what only it used.
- **One object** still for `--debug`, coverage, PGO, `LIN_SANITIZE=address`, `LIN_BC_RUNTIME`, hosts other than Linux, and `lin test` of more than one file, which already builds a file per core and would pay for the module copies with nothing to gain. `LIN_CODEGEN_PARTS=<n>` lowers the limit; `1` is the single path.

The cost is memory: the compiler holds a copy of the module per thread.

## Runtime flavours: plain and shared-refcount (#673)

`crates/lin-runtime-shared` compiles the same sources as `crates/lin-runtime` (its `[lib] path` points at them) with the `shared-rc` feature, producing `liblin_runtime_shared.a`. The feature adds atomic reference counts for values reachable from module globals (refcount word `0xC000_0000 | count`), the store hooks that promote a value stored into such a container, and the out-of-line `lin_rc_shared_retain` / `lin_sealed_shared_release` / `lin_sumnode_shared_release` / `lin_enable_store_sealing` / `lin_seal_stored` entry points. Without the feature the runtime keeps the original single immortal test in every retain and release.

`lin build` links the shared archive only when the program, or any module it imports, contains a call to an intrinsic for which `Intrinsic::spawns_threads()` is true (`async`, `parallel`, `race`, `timeout`, `retry`, `threadPool`, `worker`, `serve`, a stream `.promise()`). The same fact makes the codegen emit the shared branch in its inline retain/release sequences, a `lin_enable_store_sealing()` call at the start of `main`, and `lin_immortalize` after each top-level `val` store. Archive lookup: `LIN_RUNTIME_LIB_SHARED` if set, else `liblin_runtime_shared.a` in the directory of the selected plain archive (the repo `target/<profile>`, the installed `lib` dir, the toolchain `sysroot`); a missing shared archive is a link error. Both archives are produced by `cargo build -p lin-runtime -p lin-runtime-shared` (`cargo build --workspace` builds both), by `scripts/build-toolchain.sh` for the musl sysroot, and by the leak-count and ASan scripts.

## Design notes

Compiler-internal decisions that are neither language design nor performance. Language decisions are in
`DECISIONS.md`; implementation techniques for speed and the machinery that keeps them sound are in
`PERFORMANCE.md`.

### String interpolation token

An interpolated string lexes to a single `InterpString(Vec<InterpPart>)` token whose expression parts carry their
own token streams, parsed in isolation. Splicing interpolation tokens into the main stream interacted with the
pending-token queue and indentation tracking.

### Per-module checking

A module is type-checked in its own scope; its imports are resolved first and seen through their
`ModuleSignature`s (exported names, types, overloads, declarations). Checked modules are cached in `.lin-cache` by
source hash, import signatures and compiler fingerprint. Import cycles are checked together as a strongly connected
component with a seed-then-recheck pass (`check_scc`); peer type aliases are seeded in a second sweep so value
signatures carry the right representations. A member's types depend on its peers, so a cycle is cached as one
entry (`scc_cache_key`): every member's source in check order, and the signature of everything outside the cycle
that any member imports, directly or not.

All of this is `lin-check`'s `modules`, which `lin check`, `lin build` and the language server share. The compiler
stops at the first module that fails and keeps checked modules in `.lin-cache`; the server (`OnError::Skip`) leaves a
failing module out, keeps them in memory, and keeps the whole result of a document's imports until a file of it
changes.

### Runtime archive

`lin-runtime` is a Rust `staticlib` of C-ABI symbols that generated LLVM IR declares; binaries are self-contained
(fully static on Linux with the bundled toolchain, § Bundled linker). There are two flavours, plain and shared-refcount (see
"Runtime flavours" above).

### Closure capture analysis

Captures are found while checking: a read of a binding defined outside the innermost function's entry scope depth
is a capture. Captures are sorted by slot so environment layouts are deterministic.

### Null-coalescing lowers to existing forms

`a ?? b` lowers in the checker to `{ val tmp = a; if tmp != null then tmp else b }`, so it reuses the `if` and
null-test narrowing, ownership and RC paths unchanged; codegen has no `??` case. `Expr::Coalesce` exists only so the
formatter can write `??` back out as written. New syntactic sugar should follow this pattern.

### `return`

`return` (ADR-050) is `Expr::Return` in the AST and is checked, typed and lowered as a real construct.

- **Placement** (`lin-parse/src/return_check.rs`, run at the top of `Checker::check_module`): `return` must be a
  statement of a function body (directly, or as the body of an `if` branch / `match` arm / nested block in statement
  position, or in a branch of a `val`/`var` initialiser). Module level and operands are errors. A function body is a
  multi-statement body (`Checker::is_block_body`) when it is an `Expr::Block` with more than one statement; a block of
  a single expression behaves exactly like a single expression written on the `=>` line.
- **Checking** (`checker/returns.rs`): each function pushes a `RetFrame` (declared type, expected-type hint, the types
  returned so far). A `return` in *tail* position is just its value, so tail shapes, narrowing, `is_tail_call` and TCO
  are exactly those of an implicit-return body. Any other `return` becomes `TypedExpr::Return` of type `Never` whose
  value is checked against the declared type (with expected-type propagation) and recorded in the frame. The function's
  result type is the union of the body's tail type and the returned types; the body block's own `ty` is then set to that
  type so an inlined body knows its exit type. In a multi-statement body a tail expression that is not `return`/`if`/`match`/block
  is *discarded*: the end of the body yields `Null`, which is an error ("missing `return`") when the declared type
  excludes `Null`. A `: Null` function discards any returned value.
- **Control flow**: `Never` drops out of `if`/`match` joins (`join_branch_types`, `unify_types`). A statement that
  diverges (`Checker::diverges`) makes the rest of its block unreachable (warning) and applies the narrowing of the
  other branch to the following statements (`narrow_after_diverging`), so `if r is Error then return r` narrows `r`.
  A branch that diverges contributes nothing at the join of the flow analysis (`checker/flow.rs`): its widenings are
  undone and not added to the join's kills, and the facts `narrow_after_diverging` re-applies are dropped only when the
  surviving branch widened the variable (or assigned inside a place it names). Every `return` value and tail leaf is
  materialised in the function's result type (`adopt_result_values`), like the branches of an `if`/`match` join.
  Scoping, shadowing and local-function hoisting are those of an ordinary block, because no code moves.
- **Lowering** (`lin-ir/src/lower/func.rs`): `FuncBuilder.ret_exits` holds one `RetExit` per function or inlined lambda
  body. `return v` lowers `v`, coerces it to the exit type, jumps to a single shared `ret_exit` block and continues in a
  dead block (`diverged_blocks`, like the code after a `TailCall`). `finish_ret_exit` adds the fall-off value and emits a
  `Phi` at the exit; the existing return-coercion code then runs once on that phi. `rc_insert` derives ownership from
  liveness after lowering, so owned locals live at an early exit are released on that path like on any other branch;
  captured-`var` cells made on a path that leaves early are freed at the exit. Inlined combinator lambdas
  (`inline_lambda_body`, the packed-view variant and the direct body sites) open their own exit, so a `return` leaves only
  the lambda. Compile time and code size are linear: nothing is duplicated.
- **`lin migrate-return`** type-checks under the old meaning (`Checker.legacy_block_tail`, set from the compile
  crate's `MIGRATING` flag; a body with no statement-position `return` keeps its old value; only multi-statement bodies get a `return`) and uses a separate
  `.lin-cache` key salt so a normal build and a migration never read each other's cached modules.
- **Warning**: an unannotated multi-statement body whose final statement is a pure value expression (arithmetic,
  identifier, literal, literal array/object, index read) or a call with a non-`Null` result warns that the value is
  probably a forgotten `return`. A function checked against an expected function type (a callback argument) is exempt
  for calls, since it may end in a call made for its effect; assignments never warn.

### `fromJson` and `is <Record>` share one schema interpreter

Codegen emits a compact static schema descriptor per call site (`DescEncoder`), and one runtime interpreter walks
value and descriptor together (`lin_from_json`, `lin_matches_schema`). This keeps generated code O(1) per site and
makes recursive types a table back-edge. Rejected: per-site inline LLVM validation (code bloat, recursive helpers)
and per-type generated validators (heavy IR, cycle handling).

After validation `fromJson` rebuilds the value once in `T`'s storage (`lin_from_json_typed`,
`lin-runtime/src/typed_decode.rs`), following a static layout tree codegen emits from `T`
(`codegen/typed_layout.rs`): records as structs, lists of records as pointer arrays, number lists
packed, sum members as nodes. Typed code therefore unboxes the result without converting it. Left in
the parsed storage it would be converted to a fresh copy at every use, and writes through one use
would not reach the next.

`T.fromJson(readJson(path))` is one call, `lin_read_json_typed`, when the parsed value has no other
use (`lin-ir/src/json_source_fuse.rs`). It parses records, lists and string-keyed maps directly by the same
descriptor and layout tree (keys in the order of the text and a repeated key in its first place with its
last value, as `readJson` has them), a sum type's object into the map its projector reads, and a `T | U` as the one member that can
hold the JSON object or list met, whatever the members are. It gives up on anything but success, running `readJson` and `fromJson` instead, so
there is one source of errors. A `replace` of `readJson` turns the pass off.

### Error recovery

After a failed top-level statement, `synchronize()` stops only at a Newline/Dedent or at a statement keyword in
column 1, so an error deep inside a delimited group (where newlines are suppressed) skips past the whole group
instead of resuming inside it. A depth counter was rejected: the opening brackets are consumed before recovery
starts, and a parser-wide counter would be corrupted by the postfix save/restore backtracking.

### Bundled linker

On Linux `lin build` links fully static musl executables with LLD built into `lin` (feature `embedded-lld`, LLVM 22
libraries, run as `lin __lin-lld` in a child process) and a sysroot shipped beside it (`crt*.o`, `libc.a`,
`libunwind.a`, a musl build of `lin-runtime`), so users need no C compiler. The toolchain is stamped with a hash of
the runtime sources and used only on an exact match. Codegen keeps the gnu triple; the object only references
`lin_*` and plain C/libm symbols. `LIN_LINKER=auto` uses the bundled toolchain when usable, else the system `cc`;
coverage/PGO builds, user `import foreign` libraries and an explicit `LIN_RUNTIME_LIB` always use `cc`.
Rejected: shipping rustup's `rust-lld` (dynamically linked against a 200 MB `libLLVM.so` of another LLVM version), a
separate static `ld.lld` (a second copy of LLVM), a glibc sysroot (static glibc is unsupported; dynamic linking
needs the host's dev files).

### Type classification

`lin_check::classify::classify(&Type) -> TypeClass` (`Scalar`, `Heap(kind)`, `NullableRecord`, `NullableSum`, `Sum`,
`NamedNullable`, `Boxed(kind)`) is the single answer to "what kind of runtime value is this type"; the class
predicates of `lin-ir` and `lin-codegen` are queries on it, and deliberate differences between their views are
separately named queries.

### Declaration identity

Every `type` declaration has the id `Name@<tag>`, the tag a hash of the declaring module's path relative to the
project root (`std/…` for the stdlib), so identical files at different paths stay distinct, comment edits do not move
ids, and ids are the same on every machine. `Type::Named` references and record/map names carry the id; display strips
the tag. Each module persists its declarations, and importers are seeded with those of every module resolved so far.

### Canonical module identity

While the import graph is built every import path is rewritten to the module's canonical key (`std/…` or
`./path/from/project/root`), so the checker, signatures, cache, `replace` and symbol mangling key on identity and
each module compiles once. User-module symbol prefixes append a hash of the key, since sanitising path characters
alone is lossy.
