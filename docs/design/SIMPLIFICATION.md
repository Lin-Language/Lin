# Simplifying Lin without giving up runtime performance

Status: analysis and design proposal. No compiler code is changed by this document.
Baseline: `master` at `526ed750` (2026-12-03). All file:line references are to that commit.

The question: can the architecture, the language and the compiler be made simpler, so that the
representation/ownership bug class of the last two days becomes hard to write, without losing the
measured performance in `docs/PERFORMANCE.md`?

Short answer: yes. The bugs come from three structural properties of the compiler, not from the
choice of fast representations. Fixing those properties does not require slowing anything down, and
two of the proposed changes should make common programs faster.

---

## 1. Executive summary

### What is actually wrong

1. **The source `Type` is the only type the backend has, and it does not determine the
   representation.** Two values with equal `Type` can have different physical forms (a record can
   be a packed struct or a hash map; `Type` equality ignores the `sealed` flag,
   `crates/lin-check/src/types.rs:102`). So representation is re-derived from `Type` on demand by
   **210 predicate functions** across three crates (42 in `lin-check`, 128 in `lin-ir`, 40 in
   `lin-codegen`), plus a flow analysis (`lin-ir/src/repr.rs`) whose own comments say it *mirrors*
   what codegen will do.
2. **The IR is flat but not lowered.** `Coerce`, `Index`, `IndexSet`, `MakeObject` and `Push` are
   overloaded on source types; codegen performs a second lowering to pick the runtime path
   (`compile_ir_index` is 720 lines, the two `Coerce` functions have 62 `return` statements). The IR-side
   passes that need to know the outcome (`repr.rs`, `index_result_convention`,
   `container_insert_convention`) restate codegen's decision in a second place. There are 234
   source lines containing "lockstep", "mirrors", "must agree", "in sync" or "byte-identical".
3. **Ownership is decided per call site, from the shape of the source expression, against a
   runtime whose conventions are not uniform.** Lowering has 151 `register_owned` calls and 114
   hand-placed RC instructions; "fresh +1" is decided by a syntactic test on the typed AST
   (`expr_is_fresh_alloc`). Codegen then emits more than 80 further retain/release/clone calls inside
   `Coerce`/`Index`/`MakeObject` that the IR never sees, so the IR-level RC verifier cannot check
   them.

A fourth, smaller problem: type identity for layout purposes is a bare `String`
(`Type::Named(String)`), resolved through three thread-local registries
(`types.rs:1284-1293`).

### Two findings that change the picture

- **"Records are always packed" is not true today.** A named record with any field of type
  `String | Null`, `Int32 | Null`, `T[] | Null`, a function, or `AnyVal` is a `LinMap`, and every
  field read is a hashed `lin_map_get` (measured, §2.3). So is an un-annotated record literal.
  This is the root of the "unsealable record" bugs (#181, #208, #180) and a silent performance
  cliff on a very common shape.
- **Three of the representations fire on no benchmark.** Across all 40 programs in `benchmarks/`
  and `benchmarks/compare/`, codegen emits zero columnar (0xFC) and zero inline (0xFE) record
  array allocations (§2.4). `PERFORMANCE.md` §5.7 already says so: "merged, verified, and
  neutral — but they fire on nothing in the current benchmarks".

### Ranked recommendations

| # | Recommendation | Expected impact | Cost | Performance |
|---|---|---|---|---|
| 1 | **Boundary-crossing differential fuzzer** plus a leak-count oracle, and put the typed RAPTOR port back in CI (it does not compile on master today). | Finds the remaining bugs mechanically; is the safety net for every later stage. | S (about 1 week) | None |
| 2 | **One representation classification, computed once.** A single `classify(Type) -> Repr` with four classes; every predicate becomes a query on it; then temps carry their `Repr` in the IR and `Coerce` is chosen from one conversion table. | Removes the "IR and codegen each compute the predicate" class by construction. Deletes most of the 210 predicates and the repr flow analysis. | M then L (1 week for the classifier, 4 to 6 weeks for repr-explicit IR) | None. Gate: byte-identical LLVM IR on the corpus. |
| 3 | **Fewer representations**: delete columnar and compile-time inline arrays now; make every record packed (total sealing); make a sum a record with a variant tag and nullability an attribute of a pointer; store pointer-typed elements raw in arrays and maps ("a value has one representation wherever it is stored"). | Shrinks the conversion matrix from about 60 hand-written arms to about 10 table entries. Removes materialization. | S for the deletions; L + L for sealing and unification (3 to 4 weeks each) | Positive: nullable-field records go from `map_get` to a constant-offset load; sum to `AnyVal`, `S[]` reads and record `==` stop allocating. |
| 4 | **Module-qualified nominal identity** (`DeclId`) for every declared type; delete the thread-local alias registries. | Closes the name-collision class (#198, #211, #223, #268) and gives layouts a stable key. | M (1 to 2 weeks) | None |
| 5 | **Ownership as an IR property with one uniform convention**, verified exactly, then inserted by a pass (true Perceus) rather than by hand at 151 sites. | Removes the leak / double-free class by construction. Deletes the three `*IfDistinct` instructions and `FreeBoxShell`. | XL (6 to 8 weeks), last | Neutral to slightly positive. Gate: static and dynamic RC-op counts do not rise on the corpus. |

Language-level changes (§3.6) are smaller wins and are mostly optional: make the residual
`AnyVal -> scalar/array` cast a checked conversion, make mutable containers invariant (not only
numerically), and reconsider index-place narrowing. None is required for recommendations 1 to 5.

The order matters. Recommendation 1 and the classifier half of 2 are cheap and reduce risk for
everything else. Representation reductions (3) should land *after* the conversion table exists, so
each one is a table edit plus runtime work rather than another sweep through 60 call sites. That is
the lesson of the last two days: changing representations inside the current scattered structure is
what produced the bugs in the fixes.

---

## 2. Findings

### 2.1 Bug-class evidence

`gh issue list --state closed` returns 154 issues. Classifying titles by keyword (rough, categories
overlap):

| Symptom or area in title | Count |
|---|---:|
| Memory or representation symptom (leak, UAF, segfault, crash, garbage, wrong value) | 83 of 154 |
| ... of those, mentioning records / sealed / recursive records | 48 |
| ... mentioning an array or map store or read | 44 |
| ... mentioning `T \| Null` / nullable | 26 |
| ... mentioning a combinator (`map`, `reduce`, `filter`, `zip`, ...) | 18 |
| ... mentioning sum types | 14 |
| ... mentioning `AnyVal` / `fromJson` / `is` | 11 |
| ... mentioning closures or indirect calls | 9 |
| Leaks (all issues) | 30 |
| Crash / UAF / double free (all issues) | 34 |
| Checker false errors (exhaustiveness, inference, false rejection) | 19 |

Of the 116 issues numbered 97 or higher, 77 are in the memory/representation group. In the last
three days `crates/` took 466 commits (240 merges), +32.6k / -5.7k lines. The comment density tells
the same story: `UAF|use-after-free|double-free` appears 113 times in `lin-ir` source and 34 times
in `lin-codegen`.

The project's own ADRs describe the pattern repeatedly:

- ADR-065: "the same fact was decided in N independent places that had to be kept byte-for-byte in
  lockstep, with any drift an ASan-only-catchable UAF."
- ADR-069 (as-built note): "The sealed-eligibility gate is duplicated 4-5 times ... This is the
  'decided in N places' fragility the reset was meant to end." and "Do not trust the 'single owner
  / no flow-sensitive choice' prose above as a description of the current code."
- ADR-067 on the raw nullable pointer: "Enumerating escape sites to materialise at each ... is a
  fix-for-a-fix chain that never closes." (ADR-069 and ADR-095 then adopted the raw pointer
  anyway; ADR-095's "boundary addendum" lists four follow-up issues.)
- ADR-064: "for representation changes, ASan-green != correct".

### 2.2 Representation inventory

**Where a value's physical form is decided today.**

| Logical value | Physical forms | Decided by |
|---|---|---|
| Scalar | LLVM register value | type |
| `Scalar \| Null` | (a) boxed `TaggedVal*`; (b) flat `{i1, i64}` aggregate | (b) by a flow analysis, `repr::mark_flat_nullable` (`repr.rs:1385-1600`), which proves every def and use can handle it |
| Record | (a) sealed struct pointer; (b) stack alloca with immortal RC; (c) `LinMap` (unsealed, see §2.3); (d) `TAG_RECORD` box; (e) `TAG_MAP` box; (f) inline payload in a 0xFE array; (g) columns in a 0xFC array | `Type::sealed_fields` (`types.rs:699`); `MakeObject` "all fields present, no spread" (`repr.rs:471`); `escape.rs` for (b), (f), (g) |
| `Record \| Null` | (a) raw nullable sealed pointer (`Layout::NullableRecord`); (b) boxed, when the record is not sealable or the form is `Named(n) \| Null` over a non-record | `Type::nullable_sealed_record` (`types.rs:966`), `is_named_nullable_union` (`repr.rs:388` and `codegen/types.rs:894`), and the repr of the source temp |
| Sum (union of tagged records) | (a) `*SumNode`; (b) boxed union of maps when not eligible; (c) `TAG_SUMNODE` kept-packed box; (d) `TAG_MAP` materialized box | `Type::sum_type_discriminant` (`types.rs:796`), which reads the thread-local alias registries |
| `Sum \| Null` | (a) raw nullable `*SumNode` (`Layout::NullableSumNode`); (b) boxed | `Type::nullable_sum` (`types.rs:992`) |
| Array | one `LinArray` header, five element storages: tagged 0xFF, flat scalar (10 kinds), 0xFE inline records, 0xFD record pointers, 0xFC columnar | element type; `MakeArray.inline` / `.columnar` set by `escape.rs` |
| Map | one `LinMap` header; key kinds string / int / dense (`map.rs:69-77`); value slots homogeneous 8-byte or MIXED 16-byte (`map.rs:34-46`) | runtime, at insert time |
| Dynamic value | `TaggedVal` box, 26 tag values, one retired (`lin-common/src/tags.rs`) | type (`AnyVal`, non-packable unions, erased generics) |
| Promise, Shared, Stream, handles | tagged boxes with their own refcounts (ADR-103) | type |

The `Repr` lattice in `repr.rs:129` has six constructors and `Layout` (`repr.rs:48`) has six more.
That lattice does not cover flat arrays, map kinds, or the tagged-box sub-forms, which are
distinguished only by `Type` predicates.

**How many places decide or recheck.** Counting non-test functions that take a `Type`, `Repr`,
`Temp` or `TypedExpr` and return `bool` or `Option`, with a representation or ownership keyword in
the name:

| Crate | Predicates | of which `bool` |
|---|---:|---:|
| `lin-check` | 42 | 22 |
| `lin-ir` | 128 | 91 |
| `lin-codegen` | 40 | 25 |
| **Total** | **210** | 138 |

The core gates (`sealed_fields`, `sum_type_eligible`, `nullable_sum`, `nullable_sealed_record`,
`sealed_array_elem`) were centralised in `lin_check::types::Type` and the other crates delegate
(`repr.rs:328-410`). That was a real improvement. The *composite* classifications built on them
were not centralised, and they have drifted:

| Question | Definitions | Differences |
|---|---|---|
| "Is this a boxed `TaggedVal*`?" | `lower::is_union_ty` (`lower/coerce.rs:242`, 112 uses), `Codegen::is_union_type` (`codegen/types.rs:77`, 129 uses), `ownership_verify::is_union_owning_ty` (`:507`), `rc_elide::is_union_clonebox_ty` (`:992`) | The lowerer excludes nullable records and nullable sums. Codegen excludes only nullable sums. `rc_elide` excludes neither. |
| "Is this a concrete refcounted pointer?" | `ir::is_concrete_rc_ty` (`ir.rs:841`), `lower::rc::is_rc_type` (`lower/rc.rs:10`), `Codegen::ty_is_concrete_rc` (`codegen/types.rs:466`), `rc_verify::ty_is_owned_heap` (`:213`) | `lower/rc.rs:3-9` is headed "DIVERGENCE from `ir::is_concrete_rc_ty`": nullable records are in one and deliberately not the other. Sum types are excluded from all of them and handled by separate guards. |
| "Does crossing from A to B need a conversion?" | `type_repr_differs` (`lower/combinator.rs:892`, about 130 lines, 20 uses) plus `scalar_numeric_repr_differs`, `int_width_repr_differs`, `flat_scalar_array_repr_differs`, `anon_object_slot_repr_differs`, `nested_sealed_repr_change`, `sealed_repr_differs` (codegen), `monomorphize::repr_differs` | Seven functions. The lowerer decides *whether* to emit `Coerce`; codegen decides *what it does* (below). |

Use counts for the per-representation predicates show how wide each representation's footprint is:
nullable sealed record 109 call sites across the three crates, nullable sum 114, named-nullable
union 38, sum eligibility 133, sealed fields 176.

**The conversion matrix is implicit and exists twice.** The lowerer's `type_repr_differs` is a
priority cascade over `(from: Type, to: Type)`. Codegen's `compile_ir_coerce_with_repr`
(`codegen/match.rs:273-531`, 33 `return`s) and `compile_ir_coerce` (`:590-971`, 29 `return`s) are a
second cascade over `(src_repr, from_ty, to_ty)`. They must agree on every cell. Codegen also uses
the LLVM value kind as a third source of truth: `val.is_pointer_value()` appears 247 times in
`lin-codegen`, 28 of them in `match.rs`, as a guard for "the IR said this but the value does not
look like it".

**The repr pass models codegen instead of directing it.** From `repr.rs`:

- `:413` "Mirrors the codegen dispatch order".
- `:468` "The repr the MakeObject DECIDE site (`codegen/mod.rs:1191`) actually produces."
- `:697-702` "A whole sealed-record element read by Index yields a PACKED struct REGARDLESS of
  whether the array is packed ... So the discriminator is the RESULT type, not the array repr."
- `:20` "Representation is flow-sensitive and per-occurrence; `Type` is flow-insensitive."

ADR-069 intended `repr.rs` to become "a pure layout calculator". It is 2,258 lines with a
union-find, seeds, a lattice join, an oracle and a verifier. The reason is real: the static type of
a temp does not determine its form. Cases found in the code:

- a `PackedStruct` temp whose static type was widened to `T | Null` with no `Coerce` (ADR-083);
- a value narrowed to a sum by control flow that "keeps the BOXED temp it was read as; only its
  static type is the sum" (`lower/coerce.rs:420-431`, which reads `builder.temp_types` to get the
  "physical type");
- `MakeObject` of a sealed type with a missing field or a spread, which builds a map;
- `Named(n) | Null`, which is a raw pointer if `n` is a sealable record and a box otherwise (#181,
  #208);
- an `Index` whose result type is `Addr | Null`, raw if the receiver is a map or array and boxed
  if the receiver is a union (`repr.rs:723-731`).

**The IR ops are overloaded.** `Index { obj_ty, key_ty, result_ty }` is one instruction. Which
runtime function runs, what form the result has, and whether the result is owned or borrowed are
decided in `compile_ir_index` (`codegen/data/index.rs:211-930`). The IR-side
`index_result_convention` (`ownership_verify.rs:415`) then restates that decision so lowering can
place RC: its comment explains each arm by citing what "`compile_ir_index` normalises".

### 2.3 Experiment: what a field read compiles to

Built with the debug `lin` from this commit, `LIN_NO_OPT=1 LIN_EMIT_IR=1`, counting runtime call
sites in each function of the emitted `.ll`. Each function is `(r: X): Int64 => r["id"]`.

| Record type | Runtime calls in the getter |
|---|---|
| `{ "id": Int64, "name": String }` (named) | none (constant-offset load) |
| ... plus `"nick": String \| Null` | `lin_map_get`, `lin_string_eq`, `lin_unbox_int64`, `lin_string_release` |
| ... plus `"age": Int32 \| Null` | same |
| ... plus `"tags": String[] \| Null` | same |
| ... plus `"cb": (Int64) => Int64` | same |
| ... plus `"extra": AnyVal` | same |
| anonymous param type `{ "id": Int64, "name": String }` | same in the generic body; a per-caller-layout specialization (`getAnon$Lp0_SObj_id_Int64_name_String`) is also emitted |
| un-annotated `val r = { "id": i, "name": "x" }` then `r["id"]` | `lin_map_alloc`, `lin_map_set` x2, `lin_map_get` |

The cause is `Type::is_sealed_heap_field` (`types.rs:643`): the admitted heap fields are strings,
arrays, maps, sealed records, eligible sums and nullable sealed records. Any other field makes
`sealed_fields` return `None` for the whole record, and it falls back to the string-keyed map.
SPECIFICATION.md §5.9.1 says a sealed record "is always a flat packed struct"; that holds only for
the eligible subset.

Related results from the same run:

| Operation | Runtime calls | Note |
|---|---|---|
| record `P` to `AnyVal` | `lin_box_record` | O(1) |
| sum `S` to `AnyVal` | `lin_summat_*`, `lin_box_map` | O(subtree): materializes the tree into maps |
| read `P` from `P[]` | sealed element pointer path | no box |
| read `P \| Null` from `(P \| Null)[]` | `lin_array_get_tagged`, tag dispatch, `lin_union_force_to_map`, `lin_map_get` x2, `lin_sealed_alloc` x2 | both the `TAG_RECORD` and `TAG_MAP` arms are compiled at every site |
| read `S` from `S[]` | `lin_array_get_tagged`, `lin_sumproj_*`, `lin_tagged_release` | O(subtree) projection per read (ADR-099 item 5 confirms) |
| field `"s": S` of a record | none | raw pointer slot |
| field `"s": S \| Null` of a record | `lin_map_get`, `lin_sumproj_*` | the nullable field unseals the whole record |
| `a == b`, both a sealed `P` | `lin_map_alloc` x2, `lin_map_set` x4, `lin_box_*` x6, `lin_tagged_eq` | both records are materialized into maps to compare |

So the form of a value depends on where it is stored, not only on its type. A sum is a raw pointer
in a local, a raw slot in a sealed record, a `TAG_SUMNODE` box in an unsealed object field
(ADR-064), and a materialized `TAG_MAP` in an array or in `AnyVal`. Every row where the stored form
differs from the local form is a conversion with a refcount transfer at each read and each write.
That is the fault line described in the brief, seen from the slot side.

### 2.4 Experiment: which representations the benchmarks use

Static count of constructor call sites in the emitted LLVM IR (user code plus inlined stdlib) for
all 29 `benchmarks/*.lin` and 11 `benchmarks/compare/*/*.lin` programs:

| Constructor | Programs with at least one site |
|---|---:|
| `lin_columnar_array_alloc` (0xFC) | **0 of 40** |
| `lin_sealed_array_alloc` (0xFE inline) | **0 of 40** |
| `lin_sealed_ptr_array_alloc` (0xFD) | 3 (`record_array_scan`, `micro_array_push_index`, `compare/interp`) |
| `lin_sumnode_alloc` | 7 |
| `lin_sealed_alloc` | 9 |
| stack-resident sealed record (`sealed_stack` alloca) | 1 (`compare/records`, 12 sites) |
| `lin_flat_array_alloc_*` | 38 (mostly inlined stdlib) |

Reading this with `PERFORMANCE.md`:

- Stack-resident scalar records are what makes `compare/records` beat Rust (200 ms vs 224 ms).
  Keep them. They are an allocation-site optimization with the normal header, not a separate
  layout.
- Flat scalar arrays carry `nbody`, `revcomp`, `knucleotide` and the byte-buffer stdlib. Keep.
- 0xFE inline arrays reach RAPTOR only through the runtime `frozen()` repack (§5.7: about 48 B per
  record saved), not through the compile-time `inline` flag.
- Columnar has no consumer at all.

One caveat I could not close: the typed RAPTOR port
(`benchmarks/compare/raptor/lin-manually-typed/src/bench.lin`) does not compile on this commit. The
checker rejects `journeyB["legs"][0]["origin"] ?? ""` ("left operand of `??` is never null"). The
load-bearing performance workload is therefore not protected by CI, and I could not include it in
the table above.

### 2.5 Ownership model as built

**Mechanism.** Lowering keeps a stack of scope frames, `scope_owned: Vec<Vec<(Temp, Type)>>`
(`lower/mod.rs:896`). A site that produces a +1 calls `register_owned`; scope exit releases what is
registered; moving a value into a container or a return calls `unregister_owned` or passes a keep
set. Counts in `lin-ir/src/lower/`:

| Item | Sites |
|---|---:|
| `register_owned` | 151 |
| `unregister_owned` / `_once` | 16 |
| `Instruction::Release` emitted | 44 |
| `Instruction::Retain` emitted | 27 |
| `FreeBoxShell` | 17 |
| `CloneBox` | 11 |
| `FreeBoxShellIfDistinct` / `ReleaseIfDistinct` / `ReleaseRawIfDistinct` | 7 / 7 / 1 |
| `Coerce` emitted | 79 |
| `expr_is_fresh_alloc` consulted | 15 |
| `free_combinator_sealed_elem` | 37 |

**Implicit conventions found.**

1. *Freshness is syntactic.* `expr_is_fresh_alloc` (`lower/coerce.rs:375`) decides "this is a +1 I
   may move" from the shape of the `TypedExpr` (call, literal, interpolation, `if` with fresh
   branches). It is not a property of the value. Four more helpers
   (`is_fresh_nr_box`, `is_fresh_nr_projection`, `is_fresh_ns_box`, `is_fresh_ns_projection`)
   answer "did this coerce allocate?" by re-deriving what codegen will do for that type pair.
2. *The runtime's store conventions are not uniform.* `lower/mod.rs:1321`: "Union elements need
   op-specific handling because the runtime is NOT uniform": `lin_push_dyn` and `object_set` retain
   the payload; `lin_array_set` and `lin_array_push_tagged` move it. ADR-041 calls the
   move-vs-retain split "the load-bearing invariant".
3. *Parameter conventions depend on the parameter's type.* `lower/coerce.rs:398`: "Json/union
   params are BORROWED: the callee never releases them"; `:362-367`: function-typed parameters are
   released by the callee. Returns are owned, except that a callee may return its borrowed
   parameter, which is why the caller needs pointer-equality guards.
4. *The `*IfDistinct` instructions are runtime patches for static uncertainty.* They free a value
   "only if it is not the same pointer as the result". They exist because the compiler does not
   know whether a result aliases an argument.
5. *Read results are owned or borrowed depending on the path codegen picks.*
   `index_result_convention` returns `Own` for arrays (a fresh box is allocated), `Borrow` for maps
   (an interior pointer, or a pointer into a per-thread scratch ring, `map.rs:43-46`, "valid until
   the next several gets"), and `Own` for unions because codegen clones one arm to normalise.
6. *Codegen performs RC the IR cannot see.* Outside `codegen/rc.rs` and the RC-instruction arms
   of `codegen/mod.rs` there are 81 emission sites of retain / release / clone / free-box runtime
   calls (33 in `data/index.rs`, 14 in
   `data/object.rs`, 12 in `intrinsics.rs`, 8 in `match.rs`). A `Coerce` that projects, a boxed
   read that clones, a transient box that is released: none of these appear as IR instructions.

**Verification.** There are two verifiers. `ownership_verify` is report-only
(`LIN_OWNERSHIP_SHADOW`). `rc_verify` is a CI gate under `LIN_VERIFY_RC=strict`, and is
deliberately under-approximate (`rc_verify.rs:25-49`): it does not track boxed-union call results,
any borrowed producer (`FieldGet`, `Index`, `EnvCapture`, `CellGet`, `GlobalValGet`, `Unbox`), any
value whose state differs at a merge, or any `*IfDistinct` / `FreeBoxShell`. Those are the places
the bugs were. Because of point 6 it also cannot be made exact without changing the IR.

ADR-065 set out to make ownership "a first-class IR fact, verified, then consumed" and reported
"3 of ~14 per-site heuristics consumed". `param_conventions` is inferred *after* lowering and read
only by `rc_elide` (`rc_elide.rs:74-90`); lowering does not consume it. The direction was right;
the migration stopped.

### 2.6 Identity

- `Type::Named(String)` is the cycle-breaker for recursive types and reaches the backend:
  `Type::Named` appears 44 times in `lin-ir` and 25 times in `lin-codegen`. Each site must guess
  whether the name is a sealed record, a sum, a sub-union or an unsealable record.
- `Type::Object::name` is "DISPLAY-ONLY" (`types.rs:109`) and erased by some rewrites.
- The sum gate, nominally a pure function of `Type`, reads three thread-local maps keyed by bare
  name: `SUM_ALIASES`, `UNION_ALIASES`, `RECORD_ALIASES` (`types.rs:1284-1293`). They are filled by
  the resolver, persisted in `TypedModule.sum_aliases`, and restored on a cache hit (ADR-100 item
  2, ADR-101 item 2). ADR-100 made lookups layout-keyed after two modules defining `Expr` collided,
  and ADR-101 item 5 records a stdlib `Duration` record turning a user's `Duration` sum's children
  into record slots.
- Codegen keeps `named_records: HashMap<String, ...>` (`codegen/mod.rs:116`). #268 (same-named
  recursive sum in two modules) is open.

### 2.7 What is solid

The parser, most of the checker, typed arithmetic, streams, async and promises, the stdlib codecs,
flat scalar arrays, fused combinator loops, and the sealed-record fast path for eligible records.
None of the proposals below touches the first five. The fast paths for the last three are kept and
become the *only* path for their types.

---

## 3. Proposals

### 3.1 (a) + (c): one representation classification and one conversion table

**Design.** A value's representation is a function of its (monomorphized, resolved) static type.
Compute it once and store it.

```
Repr ::= Scalar(ScalarTy)                    register value
       | OptScalar(ScalarTy)                 { i1, i64 }: Scalar | Null
       | Ptr { kind: HeapKind, nullable }    raw pointer, refcount at offset 0
       | Tagged                              *TaggedVal: AnyVal, heterogeneous unions, erased T

HeapKind ::= Str | Array(ElemKind) | Map(KeyKind, ElemKind) | Record(LayoutId)
           | Closure | Handle(HandleKind)
```

`Record(LayoutId)` covers records and sums (a sum is a layout with more than one variant, §3.4).
Nullability is one bit on `Ptr`, not four `Layout` variants.

Three steps, each shippable:

1. **Classifier.** Add `classify(&Type) -> Repr` next to the existing gates. Re-express
   `is_union_ty`, `is_union_type`, `is_union_owning_ty`, `is_union_clonebox_ty`, `is_rc_type`,
   `is_concrete_rc_ty`, `ty_is_concrete_rc`, `needs_owning`, `is_packed_child_ty` and the
   `*_repr_differs` family as queries on it. Where today's definitions disagree, the disagreement
   becomes visible and is either a bug or a documented special case with a test.
2. **Declared reprs.** `alloc_temp` records the temp's `Repr`. `repr::analyze` stops being the
   source and becomes a checker: declared must equal inferred, in debug and CI builds. A temp has
   one repr for its whole life; narrowing or widening that changes static type creates a new temp
   through an explicit instruction, even when it is a no-op at machine level (`Reinterpret`).
3. **Conversion table.** One function `convert(from: Repr, to: Repr) -> ConvPlan` returning the
   instruction sequence, the ownership of the result (fresh +1, or borrowed from the source) and a
   cost class (O(1) or O(size)). Lowering calls it at every boundary and emits explicit
   instructions (`Box`, `Unbox` with a tag check, `Project`, `NumCast`, `Reinterpret`). Codegen
   executes them and no longer inspects `Type` to decide a representation. `Index`, `IndexSet`,
   `MakeObject` and `Push` are split the same way into representation-specific instructions with
   fixed result repr and ownership.

With four classes the table has about ten non-identity entries:

| From | To | Operation | Result |
|---|---|---|---|
| `Scalar(a)` | `Scalar(b)` | numeric cast | value |
| `Scalar` | `OptScalar` | wrap | value |
| `OptScalar` | `Scalar` | unwrap after null test | value |
| `Ptr{nullable: false}` | `Ptr{nullable: true}`, same kind | reinterpret | same ownership |
| `Ptr{nullable: true}` | `Ptr{nullable: false}`, same kind | reinterpret after null test | same ownership |
| `Record(L1)` | `Record(L2)` | width projection (copy) | fresh +1 |
| any | `Tagged` | box: O(1) for every kind | fresh box holding +1 on the payload |
| `Tagged` | `Scalar` / `OptScalar` | checked unbox | value |
| `Tagged` | `Ptr` | checked unbox | borrowed from the box |
| `Tagged` | `Record(L)` when the payload is a map | decode / project | fresh +1 |

**Why this is not ADR-062 again.** ADR-062 *chose* packed or boxed per occurrence by dataflow and
reconciled the choices. Here nothing is chosen per occurrence: the type decides, as ADR-069 states.
The change is that the decision is stored rather than recomputed, and that the remaining
flow-sensitive cases listed in §2.2 are removed by forbidding "same temp, different static type".

**Complexity saved.** Most of the 210 predicates; the two `Coerce` cascades (about 700 lines);
`type_repr_differs` and its six siblings; the seed and join half of `repr.rs`; the `is_fresh_*`
helpers; `index_result_convention`, `container_insert_convention`, `box_shell_reclaim`,
`bound_box_moves_inner`; most `is_pointer_value()` guards.

**Performance.** No runtime change is intended. The gate for steps 1 to 3 is byte-identical LLVM
IR on the benchmark corpus and the run-equivalence corpus, the same gate ADR-065 used for its
migrations. Where a divergence is a bug fix, it is reviewed as one.

**Risk.** Step 1 is low risk. Step 3 touches every lowering site and most of codegen, and is the
kind of change that produced regressions before. It is safe only behind the fuzzer of §3.7 and the
byte-identical gate. Compile time rises slightly (one more interned field per temp).

### 3.2 (b): ownership as an IR property

**Design.** Three layers, in increasing cost.

1. **One uniform convention.**
   - Every parameter is borrowed, including function-typed ones. The callee never releases a
     parameter.
   - Every return is owned. A callee that returns a parameter or a borrowed read retains it first.
   - Every container store takes its own reference: the store retains, the caller keeps what it
     had. Moves are introduced only by the optimizer, when the stored value's last use is the
     store.
   - Every read from a container, record or box is borrowed from its parent. With §3.4's slot rule
     a read never allocates, so there is no "fresh box" read to special-case.

   Under these rules a result cannot alias an argument without holding its own reference, so
   `FreeBoxShellIfDistinct`, `ReleaseIfDistinct` and `ReleaseRawIfDistinct` have no remaining
   purpose. `FreeBoxShell` disappears with it: a box is released like any other owned value.
2. **Ownership on every definition, verified exactly.** Each instruction's signature states, per
   operand, borrow or consume, and for the result, owned or borrowed-from. The intrinsic table in
   `ownership_verify.rs:86` already does this exhaustively for the 118 intrinsics; extend it to all
   43 instructions and to the explicit conversion instructions of §3.1. The verifier then checks a
   linear discipline on the final IR: an owned value is consumed exactly once on every path; a
   borrowed value is never consumed and never outlives its parent. No exclusions for unions,
   merges or borrowed producers. This requires that codegen emit no RC of its own, which §3.1 step
   3 provides.
3. **RC insertion as a pass.** Lowering stops calling `register_owned` and stops emitting
   `Retain` / `Release`. A single pass inserts dup and drop from liveness and the signatures: dup
   before a consuming use that is not the last use, drop after the last use of an owned value that
   was not consumed. This is the Perceus algorithm the docs cite; today's `rc_elide` is a peephole
   pairing pass run over hand-inserted RC.

**Complexity saved.** 151 `register_owned` sites, 114 hand-placed RC instructions, the keep-set
and `escape_alias` machinery, `retain_borrowed_tail_args` / `note_borrowed`,
`release_owned_for_tail_call`, 37 `free_combinator_*` calls, five of the seven RC instruction
kinds, and both under-approximate verifiers (replaced by one exact one).

**Performance.** Insertion from liveness places a drop at the last use and never emits a
retain/release pair around a borrow, so it should emit no more RC than pessimistic insertion plus
pairing. Two places can cost: (a) function-typed parameters become borrowed, so storing a callback
retains where today it moves; (b) a closure that returns its accumulator unchanged does one
retain/release per call where today a pointer comparison avoids it. Both are one non-atomic
increment on paths that already make an indirect call. Benchmarks to watch: `closures`,
`micro_closure_loop`, `array_pipeline`, `compare/pipeline`, `compare/interp`,
`compare/binarytrees`, `recursion` (TCO parameter slots). Gate: the static count of RC call sites
per benchmark and a dynamic RC-op counter must not rise, and `ab.sh` timings stay within noise.

**Risk.** Highest of all the proposals. `lower/` is 17.5k lines with RC interleaved throughout,
and TCO parameter slots, `var` cells, globals, closure environments and async transfer each have
their own rules today. Layer 1 and layer 2 are worth doing even if layer 3 is deferred: an exact
verifier turns this bug class from "found by exploratory testing" into "fails the build".

### 3.3 (e): module-qualified type identity

**Design.** The resolver assigns every `type` declaration a `DeclId { module, name }` (plus type
arguments for instantiations). `Type::Named` carries the `DeclId`. A record or union that came from
a declaration keeps its `DeclId` as real, non-erasable data. Compatibility stays structural:
identity is consulted only for layout, recursion and diagnostics. Layout facts ("this declaration
is a sum with these variants", "this is a sealed record") are stored per declaration in the module
and its signature file, not in thread-locals.

**Complexity saved.** `SUM_ALIASES`, `UNION_ALIASES`, `RECORD_ALIASES` and their cache
save/restore; `record_alias_is_variant`, `sum_alias_matches`, `sum_alias_has_variants_of` (layout
comparison as a stand-in for identity); codegen's `named_records`; the "which `Named(n) | Null` is
this?" analysis of ADR-098, ADR-100 and ADR-101; the name-based overlap check in exhaustiveness
(#211). It also gives §3.1 a stable `LayoutId` and lets a sub-union of a sum keep its parent's
variant tags (§3.4).

**Performance.** None at runtime.

**Risk.** Low to medium. A cache format bump; about 140 match sites on `Type::Named`; care needed
for generic aliases and for cyclic-import SCCs (ADR-052, ADR-084).

### 3.4 (d): fewer representations

Ordered from cheapest to largest.

**D1. Delete columnar arrays (0xFC) and the compile-time `inline` flag.** Columnar is 488 lines of
runtime, 114 non-comment references in 14 files, a `MakeArray.columnar` flag, a `Layout` variant
and a runtime arm in every array walker, and it fires on nothing (§2.4). The compile-time inline
flag also fires on nothing and gives arrays value-copy semantics that contradict the reference
semantics in the spec (`repr.rs:53-56`). Keep the 0xFE storage itself as something only `frozen()`
produces, since RAPTOR's memory depends on that. If columnar is wanted later, it can come back as
an explicit opt-in (`@columnar`, as §5.7 already plans) on top of a simpler base.
*Performance:* no benchmark affected. *Risk:* low; it is a deletion.

**D2. Total sealing: every record type is a packed struct.** Give every field type a slot kind:

| Field type | Slot |
|---|---|
| scalar | inline, natural alignment (today) |
| `Scalar \| Null` | inline 16-byte `{tag, payload}` |
| pointer type (`String`, array, map, record, sum, closure) | 8-byte owned pointer (today, plus closures) |
| nullable pointer type | 8-byte nullable owned pointer (today for records; extend to strings, arrays, maps, sums, closures) |
| anything else (`AnyVal`, heterogeneous union) | inline 16-byte `TaggedVal`, new descriptor kind `KIND_TAGGED` |

Then `sealed_fields` cannot fail, the `sealed: bool` flag has no semantic role for typed records,
and un-annotated literals are packed by their inferred field list. String-keyed maps remain for
`{ String: T }` and for dynamic objects inside `AnyVal`, which is the split ADR-088 already
declares.

*Complexity saved:* the unsealed-record code paths (`BoxedArrayFieldGet`,
`sealed_repr_differs`, `anon_object_slot_repr_differs`, `nested_sealed_repr_change`,
`param_elem_is_boxed_repr`, the boxed arm of `FieldGet`, `arg_projects_unsealed_into_nullable_record`),
the "unsealable recursive record" case, and the `MakeObject` fallback for typed literals.
*Performance:* positive. Records with a nullable or dynamic field go from a hash lookup per field
to a constant-offset load; `object_access`-style code that the user did type benefits. No
benchmark relies on a typed record being a map. Memory per record falls (a `LinMap` has a header,
control bytes, an order array and 16 to 24 bytes per slot).
*Risk:* medium to large. `fromJson`, `is`, `toString`, `==`, transfer and freeze must walk the new
slot kinds; the descriptor format changes. This adds one slot kind in order to delete a whole
representation fork, and it should be built only after §3.1's table exists.

**D3. A sum is a record with a variant tag; nullability is a pointer attribute.** The sealed
header and the SumNode header are already the same size and both start `[rc | size | desc]`. Make
a sum node a record whose descriptor is selected by the variant tag, tagged `TAG_RECORD` in a box.
Then:

- sum to `AnyVal` is `lin_box_record`, O(1), instead of `lin_summat_*` plus `lin_box_map`;
- the dynamic consumers (`toString`, `==`, JSON, transfer, freeze) use the descriptor walk they
  already use for records, and the per-sum-type generated materializer and projector functions go
  away;
- `PackedStruct`, `NullableRecord`, `SumNode`, `NullableSumNode` collapse to
  `Ptr { Record(LayoutId), nullable }`.

With `DeclId` (§3.3), variant tags can be assigned per declared root sum instead of positionally
per union, so a sub-union narrowed out of a `match` shares its parent's node layout. That removes
the conversions tabulated in `PERFORMANCE.md` §5.21 ("O(subtree): the node is converted") and the
`sum_read_narrowed` / `widen_narrowed_sum_local` / `same_sum_tags` machinery of ADR-099 item 8.

*Performance:* the hot paths are unchanged (a raw pointer, an inline tag compare, constant-offset
loads), so `compare/interp`, `sum_nullable_child`, `sum_nullable_param` and the `micro_sum_*` set
should not move. Paths that materialize today get faster. One thing to measure: nodes are sized to
the largest variant today (`codegen/types.rs:1001`); sizing per variant is a memory win but changes
allocation size classes, and §5.25 shows `binarytrees` and `interp` are sensitive to allocator
behaviour.
*Risk:* large. It touches the code that was changed most in the last two days.

**D4. A value has one representation wherever it is stored.** Add a pointer element storage for
arrays (8-byte raw refcounted pointers plus an element-kind descriptor, nullable allowed), which is
what 0xFD already is for records, and use it for every pointer type: `String[]`, `S[]`,
`(P | Null)[]`, `(S | Null)[]`, `T[][]`. Homogeneous map value slots are already 8-byte payloads
with an implicit tag (`map.rs:34-46`); give typed maps a direct "load slot payload" read instead of
reconstructing a `TaggedVal` in a scratch ring. After this, storing into or reading from a typed
container is a load or store plus a retain, with no box, no projection and no change of form.

*Complexity saved:* the element-boundary conversions (`param_elem_needs_materialize`,
`sealed_array_arg_materialized`, `to_contains_sealed_array`, the array arms of `Index` codegen),
the scratch ring and its lifetime rule, and the non-uniform store conventions of §2.5 point 2.
*Performance:* positive for memory (string arrays halve their element size) and for reads (no
box/unbox per element). Flat scalar arrays are untouched. Watch `string_build`, `revcomp`,
`knucleotide`, `dijkstra`, `record_array_scan`, `map_index_signature`, `map_flat_scalar`.
*Risk:* medium to large; `array.rs` has 88 exported functions and 125 element-tag references.
Stdlib code compiled without monomorphization must still read these arrays through the boxed ABI,
so `lin_array_get_tagged` needs a boxing arm for the new storage.

**D5. Type-determined `Scalar | Null`.** Make `{i1, i64}` the representation of every
`Scalar | Null` local, parameter, return and record field, boxed only on entry to a `Tagged` slot.
This replaces the opt-in flow analysis `mark_flat_nullable` and its violation scanner (about 250
lines) with a row in the table. *Performance:* neutral to positive. *Risk:* medium.

**Not recommended for removal.** Flat scalar arrays; stack-resident records; the three map key
kinds (they are private to the runtime); Float32 tagging; refcounted promises (ADR-103). Each is
either measured as valuable or does not leak into the IR.

**Net effect on the matrix.** Today a boundary is a cell in roughly
(scalar, flat-nullable, sealed, unsealed, nullable record, named-nullable, sum, nullable sum, boxed
sum, sealed array x3, flat array, tagged) squared, populated by cascades. After D1 to D5 it is the
ten-row table of §3.1.

### 3.5 What the proposals do to the recurring failure patterns

| Failure pattern (from the brief) | Addressed by |
|---|---|
| IR and codegen each compute "raw or boxed?" | §3.1: decided once, stored on the temp, codegen does not ask |
| IR and codegen each compute "fresh +1?" | §3.1 `ConvPlan` states it; §3.2 signatures state it for every instruction |
| RC ownership implicit and per call site | §3.2 uniform convention and insertion pass |
| Registries keyed by bare name | §3.3 |
| Bugs in the fixes | §3.7 fuzzer as a gate; fewer cells to get wrong (§3.4) |

### 3.6 (f): language-level simplifications

Each candidate, with user-visible cost against complexity saved.

| Candidate | Today | Proposal | User cost | Saved | Verdict |
|---|---|---|---|---|---|
| Residual `AnyVal -> scalar / array` implicit cast | Allowed and unchecked (ADR-032: "a deliberate soundness gap (`AnyVal -> Int32` is still unchecked)") | Keep the syntax; make it the *checked* unbox of the conversion table (tag compare, runtime fault on mismatch) | None for correct programs; wrong programs fault instead of reading garbage | Closes a garbage-read class (#174, #176, #32) at the cost of one compare on a path that already loads the tag | Do it |
| Mutable container covariance into `AnyVal[]` / `{ K: AnyVal }` | `Person[]` is assignable to `AnyVal[]`; ADR-093 notes the alias can observe a foreign write; ADR-102 relies on "the runtime's flat-array write faults" | Make arrays and maps invariant in element type for non-fresh values, as ADR-102 did for numerics. `T[] -> AnyVal` (the whole value) stays. Fresh literals keep adopting the expected type. | Low to moderate: code passing a typed array to an `AnyVal[]` parameter must use a generic `<T>` or copy | Typed containers are never viewed in place at another element type: no flat-to-tagged views, no write faults, fewer array boundary coercions | Recommend; needs a usage survey of stdlib and examples first |
| Width subtyping into a named record copies | `val n: Named = wide` projects by copy (§5.9.1), so `n` and `wide` do not alias although records have reference semantics | Keep for fresh literals and for anonymous structural parameters (already layout-specialized). Consider an error with a fix-it for implicit narrowing of an existing value into a narrower *named* type. | Moderate; structural passing is a core feature | Removes a copy that silently breaks aliasing; the projection machinery stays for `fromJson` | Maintainer decision (§5) |
| Index-place narrowing (ADR-077) | `if m[k] != null then m[k] ...` types the re-read as `V` | Narrow only bindings (`val v = m[k]`), or keep and lower the re-read as an explicit checked unwrap | Low: one extra `val`, or `??` | The static type of a place read differs from its slot type, a case §3.1 otherwise has to model | Optional |
| `has T` for a named `T` | Presence only; field types not validated (§11.2) | If `has T` narrows to `T`, require the check `is` does, or restrict `has` to destructuring with fields typed from the scrutinee | Low | With packed layouts, presence-only narrowing to a typed record is unsound | Clarify; I did not verify what `has T` narrows to in the checker |
| Implicit numeric widening everywhere (ADR-091, ADR-096) | Materialised at every value position | Keep | - | It costs many `Coerce` sites but it is one cheap row of the table once centralised | Keep |
| Equality across unrelated static types | Legal, evaluates to `false` (spec §9) | Keep, or warn | - | Small | Keep |

The big representation wins (§3.4) need no language change. Total sealing in particular makes the
language *more* uniform: the user no longer has to know which field types keep a record fast.

### 3.7 (g): testing

**Boundary-crossing differential fuzzer.** A small generator, not a general program fuzzer.

- *Values:* scalar, `Scalar | Null`, string, record (all-scalar, heap-field, nullable-field,
  recursive), `R | Null`, sum (flat, recursive, nullable children), `S | Null`, arrays and maps of
  each, closures capturing each, `AnyVal` holding each.
- *Crossings:* identity function; generic identity `<T>`; closure call; partial application;
  boxed-ABI callback through a non-inlined combinator; store to and read from an array, a map, a
  record field, a `var`, a captured `var`; `if` / `match` merge; `match ... else => v`; self tail
  call argument; `async` / `await`; `toJson` then `fromJson`; `is` narrowing from `AnyVal`.
- *Program:* build a value, push it through a random chain of crossings, print it and a structural
  fingerprint.

Oracles, cheapest first:

1. **Metamorphic:** every crossing is semantically the identity, so the output must equal the
   output of the program with the chain removed.
2. **Typed vs dynamic:** the same program with the value typed `AnyVal` must print the same.
   Representation is supposed to be invisible, so the dynamic path is a reference implementation.
3. **Optimisation levels:** `LIN_NO_OPT=1` vs default must agree.
4. **Memory:** run under `LIN_SANITIZE=address`; build under `LIN_VERIFY_RC=strict`.
5. **Leak count:** a debug runtime counter of live refcounted objects that must be zero at exit
   once top-level values are dropped. ASan's leak check is not enough today because of the known
   exit-time top-level leak.
6. **Reference semantics:** mutate through one alias after a crossing and read through the other.
   This is the check that would have caught #271.

ADR-064 already observed that the bugs were found "ONLY by behavioral + ASan testing of the
canonical build-in-a-function-and-return and store-in-a-container-and-read-back shapes". This
automates exactly those shapes. Seeds that fail become integration tests.

**Other gates.**

- Compile the typed RAPTOR port in CI (`lin check` at minimum). It is broken on master now.
- A benchmark IR snapshot: for refactor stages, per-function LLVM IR must be byte-identical; for
  all stages, the count of runtime call sites in each benchmark's hot functions must not rise
  without a note in the PR. This is cheap and catches performance regressions that timing noise on
  a shared machine hides (§5.20 and §5.24 both mention the noise).

---

## 4. Performance guard, per proposal

| Proposal | Benchmarks that could move | Why it should not regress | Gate |
|---|---|---|---|
| §3.1 classifier, declared reprs, conversion table | all | Same decisions, stored instead of recomputed | Byte-identical LLVM IR on `benchmarks/` and the run-equivalence corpus |
| §3.2 uniform convention | `closures`, `micro_closure_loop`, `array_pipeline`, `compare/pipeline`, `compare/interp` | At most one non-atomic increment per indirect call in two specific shapes | RC call-site count and dynamic RC-op count per benchmark |
| §3.2 insertion pass | all heap-using benchmarks; `recursion` and `micro_tailrec_walk` for TCO slots | Liveness-based placement emits no more RC than pessimistic insertion plus pairing | Same, plus `ab.sh` |
| §3.3 identity | none | Compile-time only | Test suite |
| D1 delete columnar / compile-time inline | none (0 of 40 use them) | Nothing to lose; `frozen()` repack kept for RAPTOR | Typed RAPTOR RSS once it builds |
| D2 total sealing | `object_access`, `cse_field_reads`, `compare/dijkstra`, anything with nullable-field records | A hash lookup becomes a load | Timings should improve or hold |
| D3 sum as record | `compare/interp`, `compare/binarytrees`, `sum_*`, `micro_sum_*` | Hot path unchanged; only materializing paths change | `ab.sh`, interleaved, min of 15 as in §5.24; watch node size classes |
| D4 one slot representation | `string_build`, `revcomp`, `knucleotide`, `dijkstra`, `record_array_scan`, `map_*` | Fewer boxes and smaller elements | `ab.sh` time and RSS |
| D5 type-determined `Scalar \| Null` | `cse_field_reads`, `map_index_signature`, `map_flat_scalar`, `micro_map_rmw` | The flat form already wins where it applies; this applies it everywhere | `ab.sh` |
| §3.6 checked `AnyVal` unbox | `micro_float32_anyval`, `object_access` | One compare of a tag that is already loaded | `ab.sh` |

Always release builds with a release runtime (`PERFORMANCE.md` §2 warning).

---

## 5. Staged migration plan

Each stage ships on its own with tests green. Sizes are for one focused engineer and are rough.

| Stage | Content | Size | Risk | Why here |
|---|---|---|---|---|
| 0 | Fuzzer with oracles 1 to 4 and 6; leak-count oracle; RAPTOR port compiles in CI; benchmark IR snapshot gate | 1 week | Low | Best risk reduction per unit effort; protects every later stage |
| 1 | `classify(Type) -> Repr`; all class predicates derive from it; drift triaged | 1 week | Low | Cheap; shows the disagreements that exist now |
| 2 | D1: delete columnar and the compile-time `inline` flag | 2 to 3 days | Low | Pure deletion; shrinks every later stage |
| 3 | `DeclId` identity; delete the alias registries | 1 to 2 weeks | Low to medium | Prerequisite for `LayoutId` and root-sum tags; closes #268 |
| 4 | Declared reprs on temps; `repr::analyze` becomes a checker | 1 to 2 weeks | Medium | Flips authority from codegen to the IR without behaviour change |
| 5 | Conversion table; explicit conversion instructions; `Index` / `IndexSet` / `MakeObject` / `Push` split; codegen stops deciding representation and stops emitting hidden RC | 3 to 4 weeks | Medium to high | The structural fix; byte-identical gate |
| 6 | Uniform ownership convention; instruction signatures; exact verifier in CI | 2 to 3 weeks | Medium | Now possible because all RC is in the IR; delete `*IfDistinct` |
| 7 | D2 total sealing; D5 type-determined `Scalar \| Null` | 3 to 4 weeks | Medium to high | A table edit plus runtime work; first user-visible speedup |
| 8 | D3 sum as record with root tags; D4 one slot representation | 4 to 6 weeks | High | Largest matrix reduction; needs stages 3, 5, 6 |
| 9 | RC insertion pass replaces hand-placed RC, construct by construct | 4 to 6 weeks | High | Last, behind the exact verifier |
| any time | §3.6 language items, each its own ADR | days each | Low | Independent |

Stages 0 to 3 are about one month and are worth doing even if nothing after them is. Stages 4 to 6
are the architectural change and about two months. Stages 7 to 9 are where code is deleted in bulk
and programs get faster, about three months. If the budget is smaller, stop after stage 6: at that
point the bug class is caught at build time even though the number of representations is unchanged.

Rules that apply to every stage, taken from what went wrong before:

- No stage changes a representation and its ownership handling outside the conversion table once
  stage 5 has landed.
- Refactor stages are gated on byte-identical IR. Behaviour-changing stages are gated on the fuzzer
  plus `ab.sh`.
- One representation change per PR.

---

## 6. Open questions for the maintainer

1. **Total sealing (D2):** is "every typed record is a packed struct" the intended meaning of
   ADR-069 and spec §5.9.1? If so, the current behaviour for nullable-field records is a gap to
   close; if the map fallback is intentional for some shape, which?
2. **Un-annotated record literals:** should `val r = { "id": 1, "name": "x" }` be a packed struct
   with the inferred fields? It then cannot gain keys later, which the type checker already
   forbids for an `Object` type.
3. **Width subtyping by copy:** is silently breaking aliasing at a named-record boundary
   acceptable long term, or should narrowing an existing value require an explicit operation?
4. **Container invariance:** would you accept `T[]` no longer being assignable to `AnyVal[]` (with
   generics as the replacement)? I have not surveyed how often stdlib and examples rely on it.
5. **Columnar and compile-time inline arrays:** agree to delete now and re-add as opt-in later? Is
   there a workload outside the repository that uses them?
6. **Function-typed parameters becoming borrowed:** any stdlib code that depends on the callee
   owning a callback?
7. **Budget and appetite:** stop at stage 6 (bugs caught at build time), or go through stage 9
   (representations and hand-placed RC removed)?
8. **RAPTOR:** the typed port does not compile on master. Is it still the reference workload, and
   can its feed data be made available to CI or to a nightly job?
9. **`has T`:** what should it narrow to? I did not verify the checker's behaviour for a named
   `T` and it bears on soundness with packed layouts.

## 7. What I am unsure of

- The issue classification in §2.1 is keyword matching on titles. The proportions are indicative.
- The call-site tables in §2.3 and §2.4 are static counts from unoptimised IR. They show which
  paths exist, not how often they run.
- I did not run the test suite or any timing. Every performance statement about a proposal is an
  argument from mechanism plus the existing numbers in `PERFORMANCE.md`, not a measurement.
- Byte-identical IR for stage 5 may be too strict in places where the two existing cascades
  disagree with each other. Each such place needs a decision.
- D3's per-variant node sizing and D4's pointer element storage both change allocation patterns;
  §5.25 shows that small allocator effects can be worth 8% on `interp`.
- The effort figures assume the current pace of concurrent changes to `lower/` and `codegen/`
  slows while stages 5, 6 and 9 are in flight. They rewrite the same files.

## Appendix: reproducing the experiments

Build once: `CARGO_BUILD_JOBS=4 cargo build -p lin -p lin-runtime`.

Field-read experiment (§2.3): define the record types listed, one getter
`val getX = (r: X): Int64 => r["id"]` per type, build with
`LIN_NO_OPT=1 LIN_EMIT_IR=1 lin build file.lin -o out`, and list the `call ... @lin_*` sites inside
each `define` in `out.ll`.

Boundary experiment (§2.3): with
`type P = { "x": Int64, "name": String }`, `type Num = { "k": "num", "v": Int64 }`,
`type Add = { "k": "add", "l": Expr, "r": Expr }`, `type Expr = Num | Add`, write one function per
cell, for example `val arrGetS = (xs: Expr[], i: Int32): Expr => xs[i]`,
`val toAnyS = (s: Expr): AnyVal => s`, `val eqA = (a: P, b: P): Boolean => a == b`.

Benchmark experiment (§2.4): for each `benchmarks/*.lin` and `benchmarks/compare/*/*.lin`, build
with the same flags and `grep -c 'call [^@]*@lin_columnar_array_alloc'` (and the other constructor
names) in the `.ll`.

Predicate count (§2.2): non-test `fn` items in `crates/lin-{check,ir,codegen}/src` whose signature
mentions `Type`, `Repr`, `Temp` or `TypedExpr`, returns `bool` or `Option<_>`, and whose name
matches
`sealed|packed|union|flat|boxed|box_|unbox|raw|sum|nullable|repr|heap|concrete_rc|owning|owned|fresh|scalar|tagged|borrow|rc_|needs_|record|map_|is_map|float32|columnar`.
