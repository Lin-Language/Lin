# Changelog

All notable changes to Lin are documented here.
## [2.3.1](https://github.com/Lin-Language/Lin/compare/v2.3.0...v2.3.1) - 2026-12-31

2.3.1 fixes code that ran differently from how it looks, and removes most of the cost of helper functions, `find` and records in busy loops.

**Wrong results**

**An `if` indented further than its own body, inside brackets, ran the body every time.** Nothing was reported:

```
xs.for(x =>
  val y = x
        if y > 5 then
    print("big ${y}")    // 2.3.0 printed this for every item
)
```

This is now an error, as are the other layouts that were read differently from how they look:

- the body of an `if` or `else` that is not indented, which always ran
- a line that steps back to a level no block uses, which ended the `if` or the function early
- inside brackets, a value on the line under `return`, which was dropped with only a warning
- inside brackets, the body of the last `match` arm level with its arm, which ran for every arm
- an `else` that could belong to either of two `if`s

If your program has one of these it will stop compiling, and it was not doing what it shows. Untidy code that does what it shows still compiles.

**A write could be lost in an imported module.** A function taking `Number[]` that pushed onto a list of another number type changed a copy. The compiler found the mistake but only reported it when that module was checked by itself. It is now always reported.

**Wrongly refused**

- A constant read by a thread is no longer reported as changed because of an unrelated function in another module.
- A list literal in one branch of an `if` or `match` now gets the declared type when the other branch is a call:

  ```
  val pick = (n: Int32): Either[] =>
    if n == 0 then
      [one(n)]
    else
      others(n)
  ```

In the other direction, writing to a constant that a thread reads, through a list got back from a function kept in a record, is now refused as it should always have been.

**Faster**

- Moving an inner loop into a helper function no longer slows it down. In our T-REX journey planner this cost 33 to 44%.
- `find`, and `while` over a range, are as fast as a hand-written loop in the cases we measured, where they were 2 to 4% slower.
- Reading a list through a record in a loop that writes to another list.

The other benchmark programs run at the same speed as in 2.3.0.

**Formatter**

- `lin fmt` leaves a comment above a step of a method chain where it is. It used to move it into the step, and could drop a comment above a one-line chain.

### Bug Fixes

- Report the specialisation errors of an imported module
- Box a literal stored by an unspecialised generic body
- Judge a thread's constant only by the calls it can reach
- Give a list literal in a branch its declared type beside a call
- Refuse misleading indentation and keep comments on method-chain steps

### Performance

- Keep list headers across code which boxes, tests and reads a nullable number
- Do not hoist list headers past a function's calls of itself
- Give a read of a record's field its own alias class
- Place hints for reads at loaded addresses the same wherever a loop is written
## [2.3.0](https://github.com/Lin-Language/Lin/compare/v2.2.1...v2.3.0) - 2026-12-31

2.3.0 fixes a bug that could give a program wrong values, makes `frozen` values truly read-only, and speeds up loops over short lists, `flatMap` and programs that follow numbers from one list into another. Please upgrade.

**Wrong values**

**A value read from a list inside a list, map or record could be freed while still in use.** It could happen when the outer list was last used inside the branches of an `if`, and the value read from it was used afterwards:

```
val make = (n: Int32): String[][] =>
  range(0, 3).map(i => range(0, 2).map(k => "row ${n} ${i} ${k}"))

val report = (n: Int32): String =>
  var seen = ""
  var turns = 0
  val all = make(n)
  val row = all[1]
  if n > 2 then
    seen = "a ${all}"
    turns = turns + 1
  else
    seen = "b ${all}"
    turns = turns + 2
  return "${row} ${turns}"

print(report(3))    // ["row 3 1 0", "row 3 1 1"] 1, was [null, null] 1
```

Usually nothing reported an error: the program carried on with the wrong value.

**Changes to know about**

- Writing to a frozen value now fails. It used to succeed, and threads could then see different values. Where the compiler can tell that the value is frozen, it is a compile error:

  ```
  val config = frozen({ "retries": 3 })
  config["retries"] = 5    // cannot write to `config`: it is frozen, and this write would fail
  ```

  Elsewhere the program stops at the write with `cannot write to a frozen value`. Write to a copy instead: `{ ...config, "retries": 5 }`, or `deepClone(config)` from `std/object` when the value holds lists or records you want to change too. A list made from a frozen list can be written, but the records in it are still the frozen ones.
- Threads share frozen records instead of copying them.

**Faster**

- Loops over short lists, such as the few neighbours of each node in a graph: 2.0 to 2.4 ns a loop instead of 6.4 to 15.
- `flatMap` whose callback makes a small list, and `map(...).flatten()`: 0.3 to 1.0 ns an element instead of 2.6 to 4.5.
- Loops that use a number from one list to look something up in another, as graph searches do. On lists too large for the processor's caches, the next items are fetched early.
- Counted loops check the range of a list index once, before the loop, instead of on every turn.
- Joining lists with `concat`, spread or a loop of `push` copies the items in one go.
- Passing frozen records to a thread.

Two sudoku solvers in our benchmarks are 3 to 4% slower than in 2.2.1. The other benchmarks are level or faster.

### Bug Fixes

- Repack frozen record lists as before, and mark the records read out of them
- Give a list sliced from a frozen packed record list writable records
- Name the map store helpers apart and regenerate the std/async page
- Let an is test repack a frozen list as before, and update tests that wrote to frozen values
- Copy a range of a packed frozen list whose records are written
- Leave functions marked noinline out of guard inlining
- The records in a list made from a frozen list are the frozen records
- Find a loop's writes anew for each function, and test the loop shapes on frozen lists
- Keep the checks across a call whose name is a foreign symbol's too
- Judge a call by name by the symbol it resolves to when keeping list headers
- Check a range only for a loop with a turn, and read nothing through a null
- Keep a borrowed list's reference where its holder is released in a branch
- Keep a borrowed value across a store above the container it was read from
- Report a borrowed read when a container further out is stored into or released
- Report no lost borrow for a push or a number's store further out
- Report no lost borrow across a call which only freezes what it is handed
- Keep the freeze exemption to values which can hold no list of records

### Documentation

- Describe what a write to a frozen value does
- Describe frozen values in the concurrency reference
- Record the loop range checks
- Record why a loop which may leave early is not checked in front
- Record the hot call site threshold and why it is 300
- Record the hot call site threshold as a negative result

### Features

- Writing to a frozen value fails, and threads share frozen records
- Check every write to a frozen value

### Other

- Merge #1468
- Merge origin/master into perf/trex-batch
- Merge commit 'b85510cb9' into perf/short-loops

# Conflicts:
#	crates/lin-ir/src/frozen_flow.rs
#	crates/lin-ir/src/ir.rs
#	crates/lin-ir/src/unroll_hint.rs
- Merge commit '79fbd5ddcd974d5ebfc628bb5f59a19cb89cd3c4' into perf/transfers

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
- Merge commit '27c08f848' into perf/cheaper-hints
- Merge commit '2fc13125b10b6727ac88b00093692236d1c9e5c2' into batch/hints-lists
- Merge commit '5b66519c9910b2d764f7318c5fb945ff686fcfeb' into batch/hints-lists
- Merge commit 'd842ef408ccbb1582a8e0ba34936da23f857dda9' into batch/hints-lists
- Merge commit 'b7601df90' into batch/flatmap
- Merge commit 'da48d41c8cd3318bfcbbf82c33d50a09d7ccd2db' into batch/flatmap
- Merge commit '2c2f2a099dcc871d8398f7a402701dfb95ad3369' into perf/hot-inline
- Merge commit '02d4d21ef0794a759d391b1cc45799c4fa062919' into fix/verifier-holders
- Revert "Merge branch 'perf/hot-inline' into batch/flatmap-clamp"

This reverts commit 4e977dc5d8346d7b9b9b0572f28585eebcbd0f95, reversing
changes made to e80620c3f8fbc2b49cb0d6f6fb2ce36792443f7d.
- Merge commit '0854f7036d9def0eca72e52608a0c2cf26330363' into fix/verifier-holders

### Performance

- Hand a frozen record to a thread without copying it
- Keep the string and integer map stores free of a frame
- Leave out the frozen checks that cost an unfrozen write more than 2%
- Inline a guard before its worker can be inlined into it
- Keep a loop's writes vectorised where number lists may be frozen
- Drop the frozen check from stores to values no frozen can reach
- Run a counted loop without bounds checks when its whole range is in bounds
- Call the runtime on rare push paths through stubs which keep the registers
- Borrow a field of an unwritten record across calls which write
- Pop a Boolean list in line
- Leave fault calls and cold stubs out of the inliner's estimate
- Keep a loop over one row of a table of offsets whole
- Keep list headers across calls which write none
- Call the growth of a sum-node list directly
- Prefetch reads at loaded addresses in loops of loops
- Keep lists static and calls header-keeping across a range check
- Retain strings inline when copying tagged list slots
- Copy the elements of an append loop in one go
- Concat record lists by copying their pointers
- Read the header of a hinted list once where the loop keeps headers
- Copy the pointers of a generic concat of record lists
- Splice a flatMap callback block that ends in a literal
- Flatten a map of new lists as one flatMap
- Write a flatMap callback's list straight to the result
- Compare a lone Int32 index with its length without the clamp
- Inline calls in nested loops up to a cost of 525
- Lower the hot call site threshold to 300
- Read a named flatMap callback as the function's body written at the call
## [2.2.1](https://github.com/Lin-Language/Lin/compare/v2.2.0...v2.2.1) - 2026-12-26

### Documentation

- Record the Lin, Rust and RAPTOR benchmarks of 26 December

### Performance

- Store a Boolean[] one byte a value
- Hold the flags of a Boolean[] as bytes where typed code makes it
- Read and write the flags of a Boolean[] without reloading its header
- Keep a retyped list of flags right across loops and threads
- Keep a tagged element read at its old instruction count
## [2.2.0](https://github.com/Lin-Language/Lin/compare/v2.1.1...v2.2.0) - 2026-12-26

2.2.0 fixes bugs that could lose files, lose a write or give your program a wrong value, and makes syntax trees, `BigInt`, text and large files faster. Please upgrade.

**New**

- `deepClone` and `shallowClone` in `std/object`.

**Faster**

- Values of a union of records that refers to itself, such as a syntax tree or a set of rules, are held as records. A syntax tree evaluator runs 7 times fewer instructions, and a rules engine takes 116 ms instead of 141 ms. A program with many such unions takes longer to build.
- `BigInt` arithmetic creates far fewer temporary numbers. Adding up two million invoices takes 597 ms instead of 1,180 ms.
- On Linux, building a large program takes about a quarter less time (measured on three journey planners). The compiler uses more memory while it does, up to about 330 MB instead of 170 MB.
- Sorting, splitting, joining and interpolating text.
- Reading characters from short text that holds letters such as `é` or `£`. Going through an accented line takes 165 ms instead of 617 ms.
- `parallel` over a million records takes 203 ms instead of 272 ms on one core, and 195 ms instead of 218 ms on eight threads. Programs that pass records between threads take 20 to 40% less time, and some use up to about 20 MB more memory.
- Functions that return one of several records, maps, lists or strings, such as `Account | Error`. A bank ledger takes 547 ms instead of 657 ms.
- Records written as a union's value, as in `return { "state": "open", ... }` or `{ ...account, "balance": x }`. A ledger of tagged accounts takes 98 ms instead of 456 ms.
- Small functions that are called from inside a loop or a callback. The Game of Life takes 368 ms instead of 675 ms.
- `stringifyRecords` in `std/csv` is about twice as fast.
- Removing keys from a large map. A cache of a million entries that drops its oldest takes 2.6 s instead of 35.5 s.
- Sorting records by two to four fields. Sorting 10 million records by two numbers takes 1.0 s instead of 5.4 s, and `sortBy` with a list of keys 0.68 s instead of 3.4 s. A sort with a comparison function uses up to about half as much memory again while it runs.
- Grouping into lists held in a map, as in `m[k] = m[k] ?? []` followed by `m[k].push(x)`. 20 million items into a million lists takes 2.6 s instead of 3.2 s.
- Programs that look up many text keys in maps take 8 to 15% less time.
- `unique` on a long list of whole numbers uses much less memory: 307 MB instead of 801 MB for 20 million.
- `readFile` of a 500 MB file takes about half the time and half the memory.
- Looking up a large map for each record of a long list. Joining 5 million orders with a million customers takes 0.70 s instead of 1.34 s.
- Loops over the keys of a map with integer keys: about 1 ns a key instead of 6.
- Searching text that holds letters such as `é` from a position, `at` on a list of text, and `dateTime`.
- Sorting lists of `Float64`. Sorting 300,000 numbers six times takes 45 ms instead of 155 ms.
- Sorting with a comparison that subtracts, such as `(a, b) => a["at"] - b["at"]` or the same with `.toInt32()`. 2 million records by an `Int64` field takes 108 ms instead of 501 ms.
- Swapping two items of a list of records or text. Programs built around it, such as a scheduler with a heap, take 5 to 10% less time.
- Choosing the smallest or largest of three whole numbers with `if a <= b && a <= c then a else ...`. Comparing long texts by edit distance takes 184 ms instead of 355 ms.
- Going through a short list written in place, such as `[up, down, left, right].for(...)`. A grid search takes 228 ms instead of 290 ms.
- Comparing a union's tag. A program built from state machines takes 242 ms instead of 270 ms.
- Building a list of `true` and `false` values with `map`, `filter` or `push`. Turning a list into flags and counting them takes 33 ms instead of 124 ms.
- `pop` on a list of records. A depth-first search with its own stack takes 225 ms instead of 285 ms.
- Copying a list of records, as `[...xs, x]`, `append` and `concat` do. An undo history that copies its list on every change takes 304 ms instead of 339 ms.
- Small programs run up to 10% fewer instructions.

**Changes to know about**

- The number parse functions stop on text that is not a number, as the documentation says. They used to give `0`. This covers `parseInt32` and the seven others, and an empty text too:

  ```
  orders.lin:9:26: parseInt32: "abc" is not an Int32; tryParseInt32 returns null instead
  ```

  Where such text is expected, `tryParseInt32(text) ?? 0` gives the old result.
- A number that goes into a union without a member of its own type is converted, so an `is` test finds it. With `count: Int32` and `type Reading = Float64 | String`:

  ```
  val r: Reading = count
  r is Float64    // true, was false
  print(r)        // 3.0, was 3
  ```

  A `match` over such a value could end with "non-exhaustive match". A whole number above 2^53 is rounded when it goes into a union that only has `Float64` for it, as in any other conversion to `Float64`.
- A list or map of numbers is not converted as a whole, so an `Int32[]` is refused where a `(Float64 | String)[]` is expected. The message shows how to make one: `counts.map((x): Float64 | String => x)`.
- Without a written type, `if a then n else if b then 2.5 else "none"` keeps every number type: with `n: Int32` it is `Int32 | Float64 | String`.
- For a value of a union of records that refers to itself: a `{ String: AnyVal }` view is a read-only copy, so writing through it is an error and it does not show later writes to the record. Through `AnyVal`, adding a field or storing a value of the wrong type is an error, as on any other record. So is writing a field after `frozen`.
- File names and text that are not valid UTF-8 are an `Error` instead of being altered. This covers `ls`, `glob`, and the `lines`, `readText` and CSV rows of a stream.
- CSV streams refuse the delimiters that `parse` refuses.
- Passing a stream to any function uses it up, so using it again afterwards is a compile error. Before, the second read was silently empty. If the function returns the stream, use what it returns.
- Storing a value of the wrong type into a map of a tagged union through `AnyVal` is an error.
- An optional field left out of a record in a map is held as `null`, so it shows when the map is printed or turned into JSON.
- When a function declared `: Error` is called above its definition, or calls itself, and returns a record of your own type, the caller gets a copy of it, as `val e: Error = x` does.
- A number that does not fit its type is a compile error: `0x1ffffffffffffffff`, `1e999`, or `1e39` as a `Float32`.
- A keyword used as a parameter name gives a warning. It never named anything.

**Files that could be lost.** These affect earlier versions too:

- `cp` of a file onto itself, or onto a link to it, emptied the file and reported success. It is now an `Error` and the file is left alone.
- `rm("link/", { "recursive": true })`, where `link` is a link to a folder, emptied the real folder. It now removes only the link.
- `mv` of a link onto the file it points to lost the file. It is now an `Error`.

**Wrong values and lost writes**

**Unsigned numbers stored as decimals came out negative.** This happened with a `UInt8` above 127, a `UInt16` above 32,767 and so on, wherever the value went straight into a `Float64` or `Float32`. Every earlier version has this:

```
val level: UInt8 = 200
val reading: Float64 = level

print(reading)    // printed -56.0; now prints 200.0
```

**Spreading a list into a list of another number type** gave wrong values. Every earlier version has this:

```
val ints = [3, 1, 2]
val all = [...ints, 2.5]

print(all)    // now prints [3.0, 1.0, 2.0, 2.5]
```

**Sums inside a callback's record could wrap.** Part of the sum was worked out as `Int32` although the field is an `Int64`. Every earlier version has this:

```
type Payment = { "id": Int32, "pence": Int64 }

val fee: Int64 = 50
val pounds = [30000000, 5]
val payments: Payment[] = pounds.map(p => { "id": 1, "pence": fee + p * 100 })

print(payments[0]["pence"])    // printed -1294967246; now prints 3000000050
```

Without the `fee`, this used to be refused, and now compiles.

**A crash with nullable unions.** A tagged record crashed the program when one of its fields could be one of several tagged records or null. Every earlier version has this:

```
type Closed = { "state": "closed", "id": Int32, "why": String }
type Held = { "state": "held", "id": Int32 }
type Event = { "tag": "changed", "account": Closed | Held | Null } | { "tag": "none" }

val closed: Closed = { "state": "closed", "id": 8, "why": "moved" }

val show = (i: Int32): Null =>
  val event: Event = { "tag": "changed", "account": closed }
  print("${i} ${event}")

show(1)
show(2)    // could crash
```

**Large hex, binary and octal numbers became 0.** This affected numbers above the largest `Int64`, in every earlier version. `lin fmt` also wrote the 0 into the source file, so check files with such numbers that you have formatted:

```
val mask: UInt64 = 0xcbf29ce484222325    // was 0
```

**Using the result of an assignment.** When a list, map or field can hold more than one type and you stored a record in it, the result of the assignment could be garbage, or crash the program. That includes an assignment on the last line of a function or an `if`, which is its result:

```
type Card = { "last4": Int32, "name": String }
type Cash = { "given": Int32 }

val payments: (Card | Cash | Null)[] = [null, null]

val pay = (i: Int32, card: Card, ok: Boolean): Card | Null =>
  if ok then payments[i] = card else null

print(pay(0, { "last4": 4242, "name": "Ann" }, true))
// printed garbage such as {"last4": 555941952, "name": null}; now prints {"last4": 4242, "name": "Ann"}, as in 2.0.3
```

**Comparing whole numbers of different types** could give the wrong answer when one of them was negative or one type could not hold the other's values. Every earlier version has this:

```
val a: Int8 = -1
val big: UInt64 = 18446744073709551615
print(a == big)    // printed true; now prints false
```

Lists of different whole number types were affected in the same way.

**Reading a field and then writing it.** When a field can hold more than one type, such as `String | Null` or `Int32 | Null`, a value you had read from it through a list could change when the field was written:

```
type Item = { "id": Int32, "price": Int32 | Null }

val reprice = (items: Item[], i: Int32, price: Int32): String =>
  val before = items[i]["price"]
  items[i]["price"] = price
  return "${before} -> ${price}"

val items: Item[] = [{ "id": 1, "price": 10 }, { "id": 2, "price": null }]
print(reprice(items, 0, 12))    // printed "12 -> 12"; now prints "10 -> 12", as in 2.0.3
```

**Very large `UInt64` numbers as text.** Numbers of 2^63 and above were printed as negative when `map` turned them into text and `join` put them together:

```
val large: UInt64[] = [18446744073709551615, 0]
print(large.map(toString).join(","))    // printed "-1,0"; now prints "18446744073709551615,0"
```

**A write that was lost.** Storing a record in a field of a record that is held as a map stored a copy, so later writes through either name did not reach the other. The record itself is now stored.

**A value checked and then changed.** When a program checked a variable and then called a function that changed it, it could go on using the old check and crash:

```
import { print } from "std/io"

var name: String | Null = "Ann"

val greet = (): String =>
  if name != null then
    logOut()
    return "Goodbye ${name}, ${shout(name)}"
  return "nobody"

val logOut = (): Null =>
  name = null
  return null

val shout = (s: String): String => "${s}!"

print(greet())
```

This crashed. It now stops with "`name` was tested, then changed by a call, and no longer holds String; bind it to a `val` and test that". The same goes for a change made by a later part of an `&&` or `||` condition. Where the change is certain, it is a compile error.

**Other fixes**

- `val { "a": w }: { "a": Wide } = r` makes a value of the written type, as `val w: Wide = r["a"]` does. It used to share the narrower one, so numbers read through it could be wrong.
- In a function over any `Number` type, adding a record with a number above 127 or below 0 could go to a copy of the list and be lost.
- Reading a record two levels down through a list of a named nullable record no longer leaks memory.
- A function without parameter types, such as `(x) => x`, is checked against the function type it is used as. It used to be accepted as any function type and could crash.
- `is` finds a list or record type in a union that also holds `AnyVal`.
- A callback can build records with literal types where the result's type is known, as in `val conns: Conn[] = range(0, 3).map(i => { "id": i, "state": { "kind": "idle" } })`. This used to need a type on the callback.
- A function that calls itself as its last step, and holds a `var` that a callback uses, frees that `var`. A program that ran for a long time could use more and more memory.
- Comparing a number with a list or map is `false`. It used to end the compiler with an internal error.
- A declared return type also types a function written as one expression, so `(): Int32[] => xs.reduce([], (acc, x) => [...acc, x])` compiles.
- Several error messages now say what to write instead, for example for an untyped `[]` or `{}` start value of `reduce`, or a field that can be null.
- A generic type can be used above its declaration.
- Warnings about code inside `${...}` are shown.
- Reading from an empty `{}` that has no type says to add one.
- After `if account is Closed`, `{ ...account, "id": 9 }` can be used where the union is wanted, as in a `match`.
- Copying a record out of a union held in a map no longer leaks memory.
- `lin fmt` keeps the `_` in numbers such as `1_000_000`.
- The warning about a write that goes to a copy now also covers a copy handed on through another function.
- `lin test`, `lin fmt`, `lin migrate-return` and `lin clean` finish when installed packages link back to their `lin_modules` folder. Before, they could run without end.
- `parse` in `std/csv` keeps text after a closing quote in its field. It used to start a new row.
- CSV streams honour the `trim` option.
- `environ` leaves out a variable that is not valid UTF-8. It used to end the program.
- `glob` finishes on folder links that loop, and `ls` with `recursive` lists very deep folders.
- Every `std/fs` error about a file names its path: `settings.json: No such file or directory (os error 2)`.
- Running out of stack, usually from a function that calls itself without end, and running out of memory now end the program with an error message. Before, a stack overflow was a crash without one.
- Errors for a failed conversion and for a wrong write to a record give the file and line.
- `null ?? x`, and a branch of `if` or `match` that only `null` takes, no longer end the compiler with an internal error.
- Text over 4 GB is an error instead of being cut short.
- Calling a function declared `: Error` that is defined further down the file, or that calls itself, could crash.
- `substringBytes` with a negative offset, used directly as a map key, counts from the end as it does elsewhere.
- Wrong arguments to `clamp`, `toFixed`, `substringBytes`, `Decimal` arithmetic and a list's length are errors that `await` returns.

### Bug Fixes

- Give a literal the Number type expected of it
- **check**: Hold an omitted nullable field as null in map and union slots
- Filter reserves only for a source in memory and tolerates a refused reservation
- **ir**: Keep a field read through a list past a write of the element
- Fault a write through a map view of a record that went through a union
- Write through an inline record parameter that declares a union of literals
- An assignment evaluates to the value assigned, not to what its slot holds
- A store of a node into a sum's field builds, and an unread store value is not converted
- **ir**: Keep a field read through a list past a write of the element
- Print a UInt64 in a fused map and join as unsigned
- The value of a store into a sum's field is read as the sum it is
- **runtime**: Refuse an Int-keyed headers map in a response, and know every map key kind
- **map**: Re-key an empty map of the other key kind on every store
- **map**: Fault on a key of the wrong kind, and keep the generic stores out of the narrow layout
- **lsp**: Resolve imports as lin check does, import cycles included
- **ir**: The exact ownership verifier treats writing a value out as text as a read
- An assignment evaluates to the value assigned, not to what its slot holds
- A store of a node into a sum's field builds, and an unread store value is not converted
- Print a UInt64 in a fused map and join as unsigned
- Cp, rm and mv no longer destroy the file a path resolves to
- A stream does not write over a file it reads, and temp names stay in the temp folder
- A String over 4 GB is refused, not cut short
- Glob ends on symbolic links which loop
- Keep a record written to a field of a map-held record
- Name the path in ls and rm errors, list deep trees, and refuse names which are not UTF-8
- Lines() of a stream fails on text which is not UTF-8
- CSV rows of a stream fail on text which is not UTF-8
- ReadText of a stream fails on text which is not UTF-8
- Read large files in pieces of at most 1 GiB
- Glob returns an error for a match which is not UTF-8
- CSV streams refuse the delimiters parse refuses
- CSV streams trim fields and split on NUL as parse does
- Environ leaves out a variable which is not UTF-8
- Parse keeps text after a closing quote in the field, as rows does
- Commands which take a directory read each real folder once
- Give a wide literal the Number type expected of it
- Hold a map of a tagged union written through AnyVal to the union's members
- Check a function with unannotated parameters against each type it is used as
- Convert the value of an annotated destructuring as an annotated val does
- Warn of a write lost through a function argument or a child of a narrowed value
- **check**: Take two lists whose unions are written in another order as one type (#1433)
- Read a list of a named nullable record out of a field as itself, not as a copy (#1369)
- **check**: Passing a stream to any function consumes it (#1368)
- **check**: Narrow with `is` a union that holds the tested type through its AnyVal member (#1401)
- **check**: Report the function pushed into a list of another function type (#1393)
- Allow a generic type before its declaration and name a generic type that refers to itself (#1296)
- Test a narrowing that a later operand of its condition may have undone
- Give the AnyVal-union narrowing its unsure flags
- Test a narrowing that a call after the test may have undone
- A function called before its definition returns its declared type
- Report arguments outside a function's domain as runtime errors
- A number literal keeps its value or is a compile error
- Write std/random's constants as the UInt64 values they are
- Keep a negated u64 literal as the wrapped value
- Say what is wrong with a keyword as a name, a toInt64 argument and a callback's discarded value
- Spread a sum variable as the variant an if test named
- Keep accepting a keyword a pattern would bind, with a warning
- Build a literal for a sum or Null slot as a value of that type, and give a variant's such field a whole slot
- Release the reference a read of a variant's sum or Null field hands out
- Take over the sum or Null field a narrowed variant projects from a map, and release the one a variant record copies from a node
- Derive whether a projected record field is owned from how it is unboxed, and count the references every field type takes
- SortBy over UInt64 keys read them as floats; UInt8 keys skipped the packed path
- Widen unsigned integers to floats as unsigned
- Say to type the empty object a read is from, and that toFloat64 needs no cast here
- The toFloat64 message covers the unsigned types
- Widen the numbers in a callback's literals to the result its caller expects
- Hand on the warnings of an expression inside a string interpolation
- Widen the numbers a written result type reaches the same way as one the caller fixes
- Keep a suffixed literal in a callback at the type written
- Say how to write a bare lambda that is not an argument
- Check a callback result against the literal types its caller fixes
- Type a returned value a second time without discarding it
- Let the members of an expected union that a call can produce fix its result
- Retry a call against union members only where its literals are what differ
- Convert each element when a list is spread into one of another number type
- Compare values of different kinds as unequal instead of panicking in code generation
- Free a captured var's cell when a self-tail-calling function returns
- Let a declared return type a one-expression body, and say what to write in six refusals
- Keep the source walk for error advice free of unsafe code
- Patch the back edge of the boxed reduce loop, and verify the module before the passes
- Compare integers of every pair of types by value
- Give a branch only Null takes a value of the merge's representation
- Say that a stack overflow is one, on every thread the runtime runs code on
- Report running out of memory, with the size asked for, in place of a crash
- Name the file and line of checked conversion and record write faults
- Write stream output out at out of memory, and leave fallible reads their Error
- Restore the recoverable-allocation flag when the read unwinds
- Name the path in every std/fs error about a file
- Let a filter's optional reservation be refused
- Convert a number entering a written union without its type
- Refuse a union with a member the wanted union has no place for
- Keep a branch's number type in an inferred join
- Convert a number as it crosses into a union through a function value, generic call, iterator, spread or promise
- Refuse reading a list or map of numbers as one of a union that lacks their type
- See a converted function as the function it calls when a thread takes it, and never copy a list for a callback
- Keep a list's element type where its callback takes a wider union, and convert the items as they reach it
- Name a way to make a list of a wider union that works in a generic call
- Raise a runtime error when parse* is given text that is not a number
- Convert nothing on the way into a union that includes AnyVal

### Documentation

- Why recursive unions with literal-union fields are maps, and the packing that was not sound
- Record the sort without a second copy as measured
- Record the heap cut-off measurements
- Record the one-table replaceAll chain as an idea
- A replaced string is released in the store
- Record the sizing of releasing top-level values
- Record the double index test as not built
- Link and cycle cache entries; build time left open
- Record the element tag read, the unchecked union store and the split initialiser
- Record mimalloc in lin and shared cache types as measured and not adopted
- Mimalloc in lin is adopted
- Record interpolation written in place
- Record interpolation written in place
- Record the string list and natural-order sort changes
- Measured figures of the parallel capture copy
- Measured figures of page reclaim with parallel capture copy, and of the pool watch
- Regenerate the stdlib pages and the knucleotide IR snapshot (the fused map key's cold error call)
- Keep the flat-array attribute comment on the function it describes
- Update the knucleotide IR snapshot for the check on the miss path
- Note the statically answered record test
- Sum literals are built as nodes, and replacing a node in a list
- What a thread pays for transparent huge pages

### Features

- DeepClone and shallowClone in std/object

### Other

- Merge commit 'b7639c45b' into perf/map-value-stack
- Merge perf/map-value-stack into batch/41
- Merge perf/loop-element-read into batch/41
- Merge fix/1412-literal-takes-number into batch/41
- Merge fix/omitted-null-in-map-slots into batch/41
- Merge master into batch/41
- Merge fix/1412-callback-substitution into batch/41
- Merge feat/deep-clone into batch/41
- Merge docs/literal-union-negative into batch/41
- Merge master into batch/41
- Merge 42b75b6b0463555f9f48a5142093dcdc44832ae1 into batch/42
- Merge perf/filter-reserve into batch/42
- Merge docs/small-heap-cutoffs into batch/42
- Merge perf/slot-args into batch/42
- Merge 820c0821e77bad7ea7baadaab4ffe0e9801d1186 into batch/42
- Merge b6d2d30de2bd39480ee4750cbebf3cdcf1e255cd into batch/42
- Merge fix/shared-clamp into batch/42
- Merge fix/record-view-through-union into batch/43
- Add sudoku to the cross-language suite
- Merge d2ac0165e5aac02e8ad05ae4c4e4412672388add into batch/43
- Merge abb6de9d8467159f458f5022fbd9999d4045f8fb into batch/43
- Merge perf/slice-view-callbacks into batch/43
- Merge perf/fast-builds into batch/43
- Count instructions against a base compiler, once a batch
- Merge perf/instruction-check into batch/43
- Merge perf/interp-direct into batch/43
- Merge perf/lin-mimalloc into batch/43
- Merge commit 'ed1597772ab91c5e60aa679cc31bd0266b8c2cc7' into perf/scan-codegen

# Conflicts:
#	benchmarks/ir-snapshots/micro_map_rmw.txt
#	benchmarks/ir-snapshots/micro_map_rmw_local.txt
#	benchmarks/ir-snapshots/multifile_hotloop.txt
#	crates/lin/tests/integration_topics/misc.rs
- Merge perf/interp-direct docs into batch/43
- Merge fix/inline-param-literal-union into batch/43
- Merge fix/anyval-list-uaf into batch/43
- Merge UInt64 text fix into batch/43
- Merge fix for #1431 into batch/43
- Merge commit '574a6fc84d8df855621f175e0fbd329b5837cc7a' into perf/narrow-int-maps

# Conflicts:
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
- Merge f96891845aa51d57195178f773d9bf01bab6502b into batch/43
- Merge fix/1428-server-cycles into batch/43
- Merge perf/settled-walk into batch/44
- Merge perf/string-lists into batch/44
- Merge perf/small-bigint into batch/44
- Merge master into batch/44
- Merge fix/fs-data-loss into batch/44
- Merge the glob walk into batch/44
- Merge perf/field-borrow-union-store into batch/44
- Merge 5affcb8dda45d23c09e8e802c2f7006739fd1254 into batch/45
- Merge c2c9b831072d71f3d1e722abdaa8890c0f32a325 into batch/45
- Merge 2b19e299e1f67b17778da22fbe0186aea5fdd0f6 into batch/45
- Merge fix/test-walk-loops into batch/46
- Merge master into perf/union-records
- Merge perf/union-records into batch/46
- Merge perf/clamp-choice into batch/47
- Merge perf/bigint-2 into batch/48
- Merge perf/parallel-emit into batch/48
- Merge fix/literal-fields into batch/49
- Merge fix/checker-holes into batch/49
- Merge fix/everyday-checks into batch/49
- Merge the #1374 fix into batch/50
- Merge perf/short-utf8-index into batch/50
- Merge master into batch/50
- Merge fix/branch-narrowing into batch/50
- Merge perf/shared-captures into batch/51
- Merge commit '89cfeafdd' into perf/thread-costs

# Conflicts:
#	docs/PERFORMANCE.md
- Merge perf/thread-costs into batch/51
- Merge master into batch/51
- Merge perf/record-union-return into batch/51
- Merge perf/get-or-insert into batch/52
- Merge perf/map-lookup into batch/52
- Merge bfe757c4dc9764be33bd1af76c2a3417398087d7 into batch/52
- Merge 4e7b34765a86c8be3f448b6d1f30a6bdb1c083a6 into batch/52
- Merge 6db4c014eaf3f219ca920451c537cae317133037 into batch/52
- Merge perf/map-remove-amortised into batch/52
- Merge perf/list-map-functions into batch/53
- Merge master into batch/53
- Merge commit '3c8944e3cdcaf7f81c9249a763138cd77cc3b70b' into perf/large-join

# Conflicts:
#	crates/lin/tests/integration_topics/maps.rs
- Merge perf/large-join into batch/53
- Merge perf/runtime-one-codegen-unit into batch/53
- Merge fix/forward-error-return into batch/53
- Merge commit '0352a09124aa84fb8504f2990b6d22bf79a46fb6' into fix/string-number-functions
- Merge fix/string-number-functions into batch/53
- Merge the knucleotide IR snapshot into batch/53
- Merge perf/template-and-helpers into batch/54

# Conflicts:
#	crates/lin/tests/integration_topics/stdlib.rs
- Merge fix/integer-literals into batch/54
- Merge master into batch/54
- Merge perf/internal-closure-wrappers into batch/54
- Merge fix/known-type-checks into batch/54

# Conflicts:
#	crates/lin-parse/src/parser/mod.rs
#	crates/lin/tests/integration_topics/checker.rs
- Merge perf/union-literal-return into batch/54
- Merge the union-literal leak fix into batch/54
- Merge commit '3fb6dd69846b71de82b1a8d0f83a2345db40a410' into perf/float-sort
- Merge perf/float-sort into batch/55b
- Merge fix/unsigned-to-float into batch/55b
- Merge inline swaps and comparator sorts into batch/55b

# Conflicts:
#	crates/lin-ir/src/lower/combinator.rs
- Merge docs/map-walk into batch/55b
- Merge perf/min-max into batch/55b

# Conflicts:
#	crates/lin/tests/integration_topics/misc.rs
#	docs/PERFORMANCE.md
- Merge docs/map-walk into batch/55b
- Merge the literal widening into batch/55b

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge ce69aa5a6 into batch/56c

# Conflicts:
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/misc.rs
- Merge 406b8cd7c into batch/56c

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge the stack overflow message into batch/58

### Performance

- Store a string or list into a map without boxing it
- **codegen**: Take a record element's address once per pass for inner loops
- Check a thread copy's depth only when the stack is low
- Choose a clone's copy mode once, at compile time
- One copy of the deep part of a thread copy
- Overwrite a counted map value inline
- Keep a shaped map's conversion out of the frame of an integer-key store
- Reserve the result of a filter over a large list
- **codegen**: Take a record element's address once per pass for inner loops
- **rc**: A runtime call that only reads is not a write
- **runtime**: Build a replaced string once
- Decode into one buffer per stream, without zeroing or regrowing it per chunk
- Release a string replaced in a list inline
- Keep a bounds clamp that several compares share
- View a slice read inside callbacks
- **link**: Run the bundled linker on one thread
- **check**: Cache the type check of import cycles
- **check**: Build the erased types only where an overload is chosen
- Keep a module value's initialiser out of line
- Read only the tag of a list element asked for nothing else
- Store a freshly built union member without the runtime shape check
- Write interpolated strings from generated code
- Write up to 32 interpolation parts in place, with a test
- **lin**: Allocate the compiler from mimalloc, without huge pages
- **map**: Give { Int32: Int32 } maps 8-byte slots and 4-byte order entries
- **check**: Share checked modules between resolutions
- Tell a union member by its fields once its lists and maps have been walked
- Split a string into characters straight into a presized list
- Copy short pieces of a join without calling memcpy
- Free a list of strings without a call per element
- Sort strings and integers in natural order in the runtime, whatever the comparator is written as
- **bignum**: Hold a BigInt that fits Int64 without digit storage
- **ir**: No count on a field read past writes of the record's numbers
- **runtime**: Store into a list of a union without walking what it takes as is
- Std/fs reads and writes files with one copy of the content
- Trim CSV stream fields as records are handed out
- Hold the records of a recursive union as records
- Keep compile time of recursive record unions linear
- Rewrite a bounds clamp only where a loop recomputes it
- Make std/bignum operators build fewer BigInts
- Emit a large module's object code on several threads
- Index short non-ASCII strings by counting character starts
- Copy the captures of parallel tasks on their own threads
- Let a free take over a page another thread has given up
- Watch the pool queue briefly before a pool thread parks
- Return unions of heap types in registers
- Find the functions that return boxes with a worklist
- Look a map entry up once when grouping into a map
- Test 16 control bytes at once on long string-key probes
- Inline catch_fault into its callers again
- Record that 64-byte runtime alignment was measured and dropped
- Sort records by several keys from extracted keys
- Keep the key-column sort in its own runtime module
- Import float_head in its test
- Performance rows for keyed record sorts
- Remove a key from a large map in amortised constant time
- Size the set of unique over integers by what it holds
- Read a walked map and the keys of an integer-keyed map at their own types
- Read a borrowed element of a tagged list in place
- Write a record's CSV fields without copying them
- Validate a DateTime's fields without building a Date and a Time
- Record the list and map function timings
- Bank the map walk's IR snapshot
- Start later elements' misses in walks of long record lists
- Leave fields in list order to hardware prefetching
- Fetch fields ahead only in the longest record lists
- Record the field hint calls in the IR snapshots
- Put the walk's hints behind one test and keep their calls out of the loop
- Build the runtime as one codegen unit in release
- Search from a position with the string's cursor, and repeat into one allocation
- Build clamp, sign, isNaN and isFinite inline
- Trim a number's text only when an end of it can be whitespace
- Write string results once and search short strings back by their first byte
- Check the fused map key's two ends in one path when both are inside the string
- Check a substring map key's character boundaries only when the lookup misses
- Write CSV records straight into the output
- Give every function a program's module defines but main internal linkage
- Answer a record test from the static type
- Build an object literal in return position straight into its sum type node
- Build a spread of a known variant into the node from its fields
- Replace a sum node in a plain list without the general store path
- Float lists sort in the runtime, and number sort keys without a branch on the keys
- Keep the merge for nearly sorted floats, count out-of-place elements without a branch; docs
- Swap record and string list slots inline, leave number lists alone, and sort narrowed difference comparators by key
- Discard a swapping block's value, keep the two slot moves apart, document
- Record the map walk measurements
- Record the binary search and charCode measurements
- Look for a letter to change a block at a time in toUpper and toLower
- Choose between two values at each step of a three-way minimum or maximum
- Record that O3 and loop unswitching are not worth adopting
- Look at an expression before walking the type it is widened towards, and do not copy what a coercion wraps
- No retain or release for a string constant that reaches a use through a merge
- Walk a short list literal of numbers without making the list
- Record the measured cost of a first string length
- Shorten a record list inline on pop
- Take the references of a copied record list in one loop
- Write flags straight into their slots
- Release nothing for the scalar slots of a freed tagged list

### Refactor

- **check**: Move import resolution and cycle checking into lin-check
## [2.1.1](https://github.com/Lin-Language/Lin/compare/v2.1.0...v2.1.1) - 2026-12-25

2.1.1 fixes crashes and lost writes in 2.1.0, and makes many programs faster. If you use 2.1.0, please upgrade.

### Security: `serve` in `std/http`

If you run a server with `serve`, please upgrade. In 2.1.0 and earlier:

- one slow client could keep every other client waiting;
- an incomplete or ambiguous request could reach the handler as if it were complete;
- a response header value with a line break in it was sent as written, which matters if a handler copies something a client sent into a header.

All three are fixed. The size of a request body is still not limited, and the server listens on all network interfaces, so a server open to the internet should sit behind a proxy that limits requests.

### Fixed

- Changing a record inside `withLock` now changes the shared record. In 2.1.0 the change was silently lost:

  ```lin
  val s = shared({ "n": 1, "in": { "x": 1 } })
  s.withLock(v =>
    v["n"] = 5
  )
  print("${get(s)}")   // {"n": 5, "in": {"x": 1}}; 2.1.0 printed "n": 1
  ```

- Passing a list of bytes or strings to hashing, encoding, file or process functions could crash the program when the list was held in several places.
- The compiler no longer crashes on a field read in one arm of an `if` and compared afterwards. This worked in 2.0.3:

  ```lin
  val seen = if x is Named then x["name"] else "nobody"
  print("${seen == "a"}")
  ```

- `iter` with a function that builds a new string or list for each item no longer yields garbage.
- `parseQuery` keeps accented and other non-ASCII characters: `parseQuery("q=café")` gives `{"q": ["café"]}`.
- Numbers in JSON are read as the nearest `Float64`. About one in ten was off in the last digit.
- `fetch` returns the response headers, which were always empty. A body over 10 MB is returned in full, where it came back as an empty string.
- `inflate` gives an error for data that is cut short, instead of returning the part it could read.
- `readKey` returns `null` instead of waiting when there is nothing to read.

### What may behave differently

- **Parsed JSON keeps the order of its keys**, as the specification says. 2.1.0 sorted them, so a program that prints or loops over parsed JSON may show a different order.
- **A function is checked against the type declared for it** wherever it is written. This crashed when run, and is now refused:

  ```lin
  val mk = (): (Int32) => String => (x) => x   // error: the function returns Int32, not String
  ```

- **`is Error` needs a text message.** `{ "type": "error", "message": 5 }` was accepted as an `Error`, although its message can't be read as a string.
- **`serve` keeps connections open** for further requests, where 2.1.0 closed them after each response. A client that reads until the connection closes should send `Connection: close`. The new limits:
  - An idle connection is closed after 30 seconds.
  - The request line and headers must arrive within 30 seconds and be at most 1 MiB. A body may not pause for 30 seconds or average less than 1 KiB a second.
  - A response that the client stops taking is abandoned after 30 to 60 seconds. This can affect downloads slower than about 1 KB a second.
  - A malformed request gets an error status and doesn't reach the handler. A response header with a line break, or a status outside 200 to 999, is sent as a `500`.
  - The server writes `Content-Length`, `Transfer-Encoding` and `Connection` itself.

  The full list is under `serve` in the standard library reference.

### Faster

We timed 32 everyday programs on 2.1.0 and 2.1.1, and 17 of them take at least 10% less time. Some of the largest changes, in milliseconds:

| Program | 2.1.0 | 2.1.1 |
|---|---:|---:|
| Content store (hashing and lookups) | 290 | 134 |
| Rule interpreter | 366 | 171 |
| Paging through a list | 90 | 57 |
| URL router | 228 | 143 |
| Looking up rates in a table | 224 | 140 |
| Building HTML | 142 | 96 |
| Text report | 156 | 108 |
| Word tree (trie) | 143 | 102 |
| Event replay | 219 | 160 |
| Markdown to HTML | 172 | 130 |

One got slower: a sudoku solver, from 200 to 220 ms.

`serve` answers more requests, because it keeps connections open. In requests a second, for a small JSON reply:

| | 2.1.0 | 2.1.1 |
|---|---:|---:|
| 1 connection | 21,000 | 67,000 |
| 32 connections | 43,000 | 160,000 |

`lin run` and `lin build` reuse the program they built last time when nothing it was built from has changed.

### Bug Fixes

- Narrow by every test of a condition chain, and check an error literal in an if branch
- Keep the literal type of a result literal against a concrete member of a generic union
- Decide from the literal as written which member it is checked against
- **runtime**: Limit each line in linesMax, not the bytes read ahead
- **runtime**: Keep the linesMax error message
- Say that an iterator is not an array, and document range's types
- Give the column sort's push import its alias field
- Keep the walk for a tested field that a walk would still shape or mark
- Keep fault positions when a pass inserts or removes instructions
- **runtime**: Render a sink item outside the lock that exit takes
- Keep parsed JSON keys in document order
- Leave the order writeJson uses unchanged
- A field a member does not declare says nothing about whether a literal is written for it
- Emit the same code for the same source on every build
- Hold the imported modules of the column sort in an ordered map
- A default argument can hold a list too
- Fetch returns the whole body and the headers, and keeps connections open
- Build against the current liveness sets
- Keep a reducer passed by name in its own function under coverage and debug
- Is Error is false of a value whose message is not a String
- A record function used before its declaration takes records in its own layout
- Declare lin_encoding_hex C-unwind
- Keep the clone of a cell read used after the cell is freed
- Free an inlined body's var cell once
- Give every file written beside -o a name no other build uses
- Reject a twice-freed cell and a read of a freed cell's box in the exact verifier
- Report a truncated DEFLATE stream from inflate
- **runtime**: ReadKey returns Null instead of blocking when stdin has nothing to read
- Read a JSON number as the double nearest to its text
- Check a lambda against the function type declared for it
- Check the lambdas declared inside a callback
- **codegen**: Retain what an iterator buffer is given
- An unread identity conversion is not a use-after-release in the exact verifier
- **runtime**: Tell a boxed list from a list by its whole first word
- **runtime**: Do not read a string or template map as a box by its reference count
- **runtime**: Tell an empty map with any capacity and key kind from a box
- **stdlib**: ParseQuery keeps characters that are not percent-encoded
- **codegen**: Declare no memory effect on the map stores
- **codegen**: Leave a list to the record conversion
- Do not view a field of a record converted in one arm past the join
- Treat a join as boxed when any arm boxes its field read
- **parse**: Say that `?.` and `?[` are not needed
- Make serve robust against slow and broken clients

### Documentation

- Regenerate the tryMap reference
- Record that sharing types in the checker is not worth it
- Record what reading a record's lists before a loop gains
- Typed maps list their keys in insertion order, not hash order
- Record that proving while-loop list bounds gained no run time
- Record why integer and Boolean sum variants do not share constant nodes
- Record the allocation and ASCII test gains and the ideas measured on interp and optres
- Record the union field load
- Input and output against Rust, and the buffered stream sinks
- A killed program can lose the last lines of a stream sink
- Record the spread literal capacity
- Record borrowing across pure calls
- What is left between closures, records and Rust
- Put the field reader's comment back on it
- Record the bytes each kept object takes
- Note frozen for large read-only thunk inputs
- Record the threaded emission and literal val measurements and re-measure against Rust
- Map walk rule
- Small map layout measurements
- Record that releasing a tagged list's records in place is not worth a helper
- Element swap; update the particles IR snapshot
- Everyday programs, Lin and Go
- Cleanup-block releases and what else was measured in LLVM's passes
- Build time of the cleanup-block change
- The set 6 programs against Go, and what was tried after it
- **perf**: Record where Go is still ahead on three programs
- Direct calls of capturing local functions, measured and not built
- JSON against Go and Node, and what the three changes save
- Size of a binary linked with lld
- Size of a binary linked with lld, stripped and not
- **perf**: Record the standard library survey and keep its scripts
- Regenerate the std/math page
- Record the comparison of everyday programs against Go
- How literal stdlib callbacks are compiled today
- Record where the journey planners spend their time
- Record set on a String list after the inline tagged store
- The standard library's other modules against Go
- Regenerate the std/encoding reference page
- Benchmark results of 25 December

### Other

- Merge commit '99b528398' into fix/literal-in-callback-branch
- Merge test/capped-leak-tests into batch/29
- Merge commit '495ac5c1282ce48a034dc5733f478570b4d5a563' into test/faster-slow-tests
- Merge test/faster-slow-tests into batch/29
- Merge perf/type-copies into batch/29
- Merge perf/dense-liveness into batch/29
- Merge perf/json-escape into batch/29
- Merge fix/lines-max into batch/29
- Merge fix/range-array-message into batch/29
- Merge perf/fill-scatter into batch/29
- Merge perf/datetime-iso into batch/29
- Merge perf/string-reads-find into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/strings.rs
- Merge perf/slice-view-user-fn into batch/29
- Merge perf/build-cache into batch/29
- Merge perf/append-inline into batch/29

# Conflicts:
#	benchmarks/ir-snapshots/micro_string_append.txt
#	crates/lin/tests/integration_topics/strings.rs
- Merge commit '2e1c12cee' into perf/alias-rows
- Merge 8fa4b9fed into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/strings.rs
- Merge docs/map-insertion-order into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/maps.rs
- Merge a3c045d5f into batch/29

# Conflicts:
#	docs/PERFORMANCE.md
- Merge docs/loop-bounds-negative into batch/29
- Merge refactor/use-contains into batch/29
- Merge perf/string-reads into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/decode.rs
#	docs/PERFORMANCE.md
- Merge perf/sortby-columns into batch/29

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_map_entries.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge perf/sort-records into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge perf/string-loop into batch/29

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge perf/closure-call-cold into batch/29

# Conflicts:
#	benchmarks/ir-snapshots/compare__closures__closures.txt
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/micro_closure_loop.txt
#	benchmarks/ir-snapshots/micro_closure_record_arg.txt
#	benchmarks/ir-snapshots/micro_closure_typed.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/micro_sum_field_array.txt
#	benchmarks/ir-snapshots/record_nullable_fields.txt
- Merge perf/alias-rows into batch/29

# Conflicts:
#	docs/PERFORMANCE.md
- Merge commit '069ed24ad' into perf/interp-optres

# Conflicts:
#	crates/lin/tests/integration_topics/stdlib.rs
#	docs/PERFORMANCE.md
- Merge perf/dps-shell into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/stdlib.rs
#	docs/PERFORMANCE.md
- Merge perf/int-tostring into batch/29

# Conflicts:
#	benchmarks/ir-snapshots/array_pipeline.txt
#	benchmarks/ir-snapshots/async_await.txt
#	benchmarks/ir-snapshots/closures.txt
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__async_io__async_io.txt
#	benchmarks/ir-snapshots/compare__binarytrees__binarytrees.txt
#	benchmarks/ir-snapshots/compare__bytecode__bytecode.txt
#	benchmarks/ir-snapshots/compare__closures__closures.txt
#	benchmarks/ir-snapshots/compare__csvparse__csvparse.txt
#	benchmarks/ir-snapshots/compare__dijkstra__dijkstra.txt
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
#	benchmarks/ir-snapshots/compare__interp__interp.txt
#	benchmarks/ir-snapshots/compare__knucleotide__knucleotide.txt
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/compare__nbody__nbody.txt
#	benchmarks/ir-snapshots/compare__optres__optres.txt
#	benchmarks/ir-snapshots/compare__parallel__parallel.txt
#	benchmarks/ir-snapshots/compare__particles__particles.txt
#	benchmarks/ir-snapshots/compare__pipeline__pipeline.txt
#	benchmarks/ir-snapshots/compare__records__records.txt
#	benchmarks/ir-snapshots/compare__recursion__recursion.txt
#	benchmarks/ir-snapshots/compare__revcomp__revcomp.txt
#	benchmarks/ir-snapshots/map_flat_scalar.txt
#	benchmarks/ir-snapshots/map_index_signature.txt
#	benchmarks/ir-snapshots/micro_anon_layout_spec.txt
#	benchmarks/ir-snapshots/micro_array_push_index.txt
#	benchmarks/ir-snapshots/micro_closure_loop.txt
#	benchmarks/ir-snapshots/micro_closure_record_arg.txt
#	benchmarks/ir-snapshots/micro_closure_record_ret.txt
#	benchmarks/ir-snapshots/micro_closure_typed.txt
#	benchmarks/ir-snapshots/micro_const_table.txt
#	benchmarks/ir-snapshots/micro_copy_elem_read.txt
#	benchmarks/ir-snapshots/micro_copy_return.txt
#	benchmarks/ir-snapshots/micro_copy_width.txt
#	benchmarks/ir-snapshots/micro_fromjson_map.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_map_entries.txt
#	benchmarks/ir-snapshots/micro_map_record_update.txt
#	benchmarks/ir-snapshots/micro_map_rmw.txt
#	benchmarks/ir-snapshots/micro_map_rmw_int.txt
#	benchmarks/ir-snapshots/micro_map_rmw_local.txt
#	benchmarks/ir-snapshots/micro_match_nullable.txt
#	benchmarks/ir-snapshots/micro_number_list_combinators.txt
#	benchmarks/ir-snapshots/micro_push_record.txt
#	benchmarks/ir-snapshots/micro_push_typed.txt
#	benchmarks/ir-snapshots/micro_range_combinators.txt
#	benchmarks/ir-snapshots/micro_record_array_alloc.txt
#	benchmarks/ir-snapshots/micro_record_eq.txt
#	benchmarks/ir-snapshots/micro_scalar_map.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sort_strings.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_records.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_returns.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_url.txt
#	benchmarks/ir-snapshots/micro_string_append.txt
#	benchmarks/ir-snapshots/micro_string_index.txt
#	benchmarks/ir-snapshots/micro_string_interp.txt
#	benchmarks/ir-snapshots/micro_string_literal_eq.txt
#	benchmarks/ir-snapshots/micro_string_oneshot.txt
#	benchmarks/ir-snapshots/micro_string_pad.txt
#	benchmarks/ir-snapshots/micro_sum_field_array.txt
#	benchmarks/ir-snapshots/micro_sum_named_variant_chain.txt
#	benchmarks/ir-snapshots/micro_sum_tree_build.txt
#	benchmarks/ir-snapshots/micro_sum_var_chain.txt
#	benchmarks/ir-snapshots/micro_tailrec_walk.txt
#	benchmarks/ir-snapshots/micro_unique_records.txt
#	benchmarks/ir-snapshots/micro_user_hof.txt
#	benchmarks/ir-snapshots/micro_user_hof_lambda.txt
#	benchmarks/ir-snapshots/micro_while_length.txt
#	benchmarks/ir-snapshots/multifile_hotloop.txt
#	benchmarks/ir-snapshots/object_access.txt
#	benchmarks/ir-snapshots/object_equality.txt
#	benchmarks/ir-snapshots/parallel_speedup.txt
#	benchmarks/ir-snapshots/record_nullable_fields.txt
#	benchmarks/ir-snapshots/recursion.txt
#	benchmarks/ir-snapshots/shared_lock.txt
#	benchmarks/ir-snapshots/string_build.txt
#	benchmarks/ir-snapshots/thread_pool.txt
#	crates/lin/tests/integration_topics/strings.rs
- Merge perf/union-field-read into batch/29

# Conflicts:
#	crates/lin-codegen/src/codegen/mod.rs
#	docs/PERFORMANCE.md
- Merge commit '069ed24ad4bdbfe84daa73c0328b0db9e3b5b798' into perf/split-try
- Merge origin/master into perf/split-try
- Merge perf/split-try into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/stdlib.rs
#	docs/PERFORMANCE.md
- Merge commit '420f2fe1815e46d3fb78309fdef7cda2c0a8b87e' into fix/fault-spans
- Merge fix/fault-spans into batch/29

# Conflicts:
#	crates/lin-ir/src/pipeline.rs
- Merge commit '0d4aa52182ce8da62fed13288f0ebaa3ebc8fca1' into perf/write-lines
- Merge perf/write-lines into batch/29
- Merge commit '4da57eb93' into fix/1377-json-order

# Conflicts:
#	crates/lin/tests/integration_topics/maps.rs
- Merge commit '0d4aa52182ce8da62fed13288f0ebaa3ebc8fca1' into fix/1377-json-order

# Conflicts:
#	crates/lin/tests/integration_topics/maps.rs
- Merge commit '420f2fe1815e46d3fb78309fdef7cda2c0a8b87e' into fix/1377-json-order
- Merge fix/1377-json-order into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/maps.rs
- Merge perf/spread-presize into batch/29

# Conflicts:
#	crates/lin/tests/integration_topics/arrays.rs
- Merge commit 'a7a6865f91b3b42f43caa97fc2c4bea9ed4aba3d' into fix/literal-in-callback-branch

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
#	crates/lin/tests/integration_topics/narrowing.rs
- Merge perf/borrow-across-reads into batch/30

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge perf/ascii-slice-range into batch/30

# Conflicts:
#	docs/PERFORMANCE.md
- Merge perf/thread-move into batch/30

# Conflicts:
#	benchmarks/ir-snapshots/async_await.txt
#	benchmarks/ir-snapshots/compare__async_io__async_io.txt
#	benchmarks/ir-snapshots/thread_pool.txt
- Merge perf/closures-records into batch/30

# Conflicts:
#	docs/PERFORMANCE.md
- Merge perf/everyday-3 into batch/30
- Merge perf/regain-retains into batch/30

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge batch/29 into batch/30
- Merge fix/deterministic-output into batch/30

# Conflicts:
#	crates/lin/tests/integration_topics/misc.rs
- Merge perf/json-direct into batch/30
- Merge perf/thread-move-sends into batch/30
- Merge master into batch/30
- Merge perf/pad-fill into batch/31
- Merge perf/static-literal-lists into batch/31
- Merge perf/private-list-view into batch/31
- Merge master into batch/31
- Merge fix/fetch-pool into batch/31
- Merge commit 'a7fdd6832' into perf/record-reuse-2

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge batch/28 into perf/record-reuse
- Merge perf/record-reuse-2 into batch/31
- Merge fix/1385-is-field-types into batch/31
- Merge commit '9389b9b9b' into perf/table-compile-time
- Merge perf/table-compile-time into batch/31
- Merge fix/forward-named-record-fn into batch/31
- Merge perf/everyday-4 into batch/32
- Merge perf/map-omit-in-place into batch/32
- Merge perf/table-compile-time into batch/32
- Merge perf/type-clones into batch/32
- Merge batch/31 into batch/32
- Merge perf/parallel (part 1) into batch/32
- Merge commit '03b9f6660a1e746018f16811d0783d6f14c78a54' into perf/list-reuse
- Merge perf/list-reuse into batch/32
- Merge master into batch/32
- Merge docs into batch/33
- Merge perf/type-arc into batch/33
- Merge perf/map-walk-2 into batch/33
- Merge master into batch/33
- Merge perf/parallel (wake-ups) into batch/33
- Merge perf/everyday-5 into batch/33
- Merge perf/build-time into batch/33
- Merge batch 33

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
- Merge perf/anyval-reads into batch/34
- Merge fix/output-temp-names into batch/34
- Merge perf/everyday-5 into batch/34
- Merge 2e8d5bf95e611c72b4c9f9500bb0bb2ff9eec054 into batch/34
- Merge c6ac3979f21387f6d0f128a1c2f4f3b73afca46a into batch/34
- Merge 1e8a11a29f089211116a22e0ca56ec34f30e47ac into batch/34
- Merge commit '5f20381d8d422f96c2b175714a74e1d56b9bc9c1' into perf/map-remove
- Merge perf/map-remove into batch/35
- Merge d2a4bb69decd1c1745a92204ecc4bcb8e7778eb9 into batch/35
- Merge perf/string-field-read into batch/35
- Merge perf/io-6 into batch/35
- Merge a079be1178f9dbd3198505ee8177d22edf9f6f2a into batch/35
- Merge fa089329f415c6d9dc8e381e6f689879b025f591 into batch/35
- Merge perf/local-closure-ret into batch/35
- Merge batch/35 into perf/layout-effects
- Merge perf/layout-effects into batch/35
- Merge fc6ba4580f682c17adf9a4cef3901e4401a11831 into batch/36
- Merge perf/plan-once into batch/36
- Merge fix/readkey-poll into batch/36
- Merge perf/io-7 into batch/36
- Merge perf/local-recursive-ret into batch/36
- Merge docs/go-gap into batch/36
- Merge ef32b4ca31295a16d3cc4e92b07f824ecd6b0a0e into batch/36
- Merge fix/json-float-roundtrip into batch/36
- Merge 958c40731 into batch/37
- Merge fix/lambda-return-type into batch/37
- Merge perf/json-1 into batch/37
- Merge commit 'f9f57cfe87531a9e259af0e720b6e0c8a8dfa6df' into perf/lld-cc-link
- Merge perf/lld-cc-link into batch/37
- Merge fix/iter-value-uaf into batch/37
- Merge 50886ce4251b99d1129b1b6e85b6168d58219206 into batch/38
- Merge perf/stdlib-merge-math into batch/38
- Merge commit 'f9f57cfe87531a9e259af0e720b6e0c8a8dfa6df' into perf/splice-debug
- Merge perf/splice-debug into batch/38
- Merge perf/stdlib-length-is into batch/38
- Merge perf/keep-retain into batch/38
- Merge master into batch/38
- Merge perf/index-sext into batch/38
- Merge perf/stdlib-iter-fusion into batch/38
- Merge perf/store-borrow into batch/38
- Merge d2068cbca64d17fbc51b4a1d254aa6fde501e693 into batch/38
- Merge e8dd09b76185da31425e7071c034bc7a361bff53 into batch/38
- Merge fix/byte-list-read into batch/39
- Merge perf/index-sext into batch/39
- Survey the rest of the standard library's pure functions
- Merge perf/stdlib-native into batch/39
- Merge 8a43f0c5d83898af2f1074b27572c5e11a049239 into batch/39
- Merge perf/boxed-union-reads into batch/39
- Merge fix/view-past-join-1410 into batch/39
- Merge 0bc36f299fa3f35c87ac47a4ae4ec0be5f300932 into batch/40
- Merge b7639c45b909b3e4a3d3c5744dcae57fb027159c into batch/40
- Merge perf/unchanged-strings into batch/40
- Merge master into batch/40

### Performance

- Check a large type without copying it to inspect it
- **ir**: Keep liveness as bit sets and compute it only when a pair needs judging
- **runtime**: Write record keys without a scan and look for escapes a block at a time
- Vectorise loops over the elements of number lists
- Format, parse and compare ISO dates and times with fewer instructions
- **ir**: Test a string once for a searching range loop that reads it by index
- View a slice given to a function that only reads it
- Reuse the binary when nothing it was built from has changed
- Append integer and boolean parts in generated code
- **ir**: Call a val that only names a function as that function
- **runtime**: Share short split and CSV fields, and write each CSV row at its size
- Record the wall times of the CSV record changes
- **ir**: Parse a request body straight into the type it is decoded to
- Keep a list sort key as columns
- Sort a list key's columns beside a number from the first
- Classify _sortByColumns and renumber the IR snapshots
- A record sort borrows the records of its snapshot
- Some and every branch out of their loop on the predicate
- Keep the boxed path of a closure call out of line
- Outline the boxed path in async programs that emit no unwind cleanup, with a test
- **runtime**: Find CSV fields sixteen bytes at a time, and end CRLF rows in the same loop
- **runtime**: Compare and intern short CSV fields as one word
- **runtime**: Stop interning a CSV column whose values do not come back
- Return runtime scalar unions in registers, and parse before trimming
- **runtime**: Slice a known-ASCII string for parsing without walking to the bounds
- Parse a substring in place for tryParse too
- **runtime**: Take a new heap object straight from mimalloc's small-block path
- Test a string's ASCII flag with one byte load
- Leave the header of a returned record shell alone
- Format an integer converted on its own directly
- Tell a union's members apart by their fields instead of walking the value for is
- Leave out of a member test what the union already guarantees
- Word no refusal and remember no record of scalars when a walk only answers is
- Walk nothing for a field whose type holds only scalars
- Tell a record by its layout in a field test instead of looking each field up
- Load a field every union member declares alike from its slot
- Read the fields of a split in place when its list is only indexed
- Try-parse a field of a split where it is
- Keep the list of a split read in a loop or searched too often
- **runtime**: Write a stream line and its newline in one call
- **runtime**: Buffer a stream file sink that only reads files and memory
- **runtime**: Write file content without copying it or re-checking ASCII text
- Allocate a spread list literal at its full length
- Borrow a list element across calls that write nothing
- Cut a known-ASCII string at its indices without a call
- Hand an awaited result over instead of copying it when nothing else holds it
- Keep the caller's signature when an await takes its result
- Store records into lists inline and keep compiled templates
- Bank the inline record release in the particles snapshot
- **ir**: An element narrowed to a record is read without a box
- Write integral floats through the integer formatter
- Move data to a thread when the sender does not use it again
- Fill a one-byte pad in one go in padStart and padEnd
- Make list literals of lists and strings static when nothing can write them
- Read a part of a list nothing else holds where it is
- Write a spread of a dying record into it
- Write fields read from a list element into it, and fix tagged fields written in place
- Build new field values aside before writing a record in place
- **ir**: A reducer passed by name that rebuilds its record is inlined into the loop
- Decode a parsed value from its text when it is only tested before the decode
- Compile large data tables in linear time
- Search ASCII text with an ASCII form of the pattern, encode hex and ASCII code points in the runtime
- Build the template context directly from the Lin value
- Omit removes the keys from a map that dies at the call
- Keys(m)[i] reads the key from the map without listing the keys
- Build long list literals a part at a time
- Compiler analyses borrow expression types and judge only the functions that are asked about
- The length of a map's keys, values or entries is read from the map
- An AnyVal read that is only tested, compared or converted makes no box
- Send records to other threads as records
- Write in front of a dying list instead of copying it
- The copies of an object type share its fields
- Wake a pool worker only when one is needed
- Watch a worker's mailbox briefly before parking
- **codegen**: Convert a boxed record in one function per layout
- **codegen**: Keep every conversion function out of line
- Take findMap, tryMap and findLast into the caller when the lambda is written out
- Do not stamp a list spread into a list of the same element type
- Read a reversed list backwards in a walk that may stop early
- Bank the IR snapshot for the inlined findMap
- A record read out of a list takes no reference while it is only read
- Read a reversed record or string list backwards in find, some, every and findIndex
- Walk a map while filling another one made in the function
- **runtime**: A new entry holding a counted value takes the map_store fast path
- **runtime**: Find a removed map key by blocks, and build no list for omit of one key
- Compare a string field of records without boxing it
- Compress with zlib-rs at level 7
- Hold the records of a template context without a tree each
- Exchange two list elements in place
- A capturing local function returns its scalar unboxed
- Pop of a number list is inline
- **codegen**: Lay a record out once when spelling its layout and descriptor keys
- **lower**: Analyse the effects of a program's imports once, not for every module lowered
- **codegen**: Release in unwind cleanup blocks with one call
- **rc**: Work out each conversion of a function once
- Split and search backwards without building a two-way searcher per call
- Hash a short string when its ASCII state is first needed
- Keep the longer-delimiter split out of the one-byte loop
- Recursive local functions with captures return scalars unboxed
- Inline callbacks that name their enclosing local function
- Typed JSON decode takes an exactly matching scalar as it is
- A parsed object of the same shape as a recent one is built without the lock
- WriteJson writes its text itself
- **build**: Link with lld when the system C compiler does the linking
- Splice local helpers that are only ever called
- **stdlib**: Extend the first map of a merge in place
- **math**: Emit min, max, round and trunc as LLVM operations
- **runtime**: Format toFixed exactly in integer arithmetic
- Keep a helper as its own function under --debug and coverage
- **stdlib**: Read the count of a known list, String or map in length and isEmpty
- **codegen**: Answer a type test on a record from its layout
- Borrow a list element that is kept on only some paths
- Count only calls known to keep a list's elements
- Test a reloaded length against the sign-extended index
- **ir**: Walk the list itself when iterOf is consumed where it is made
- Drop the retain around a store into a list or record held by a captured var
- Release an immortal closure without a call
- **stdlib**: Count the indentation in stripIndent without a trimmed copy
- **stdlib**: Format and parse date-times with fewer intermediate strings
- Store into a tagged list inline
- Validate fromUtf8's bytes where they are
- **runtime**: Build path parts from the bytes of the path
- **runtime**: Read a flat UInt8[] in place
- **stdlib**: Base64, hex and percent coding in the runtime
- **stdlib**: Shuffle and sample draw from a scalar state
- **ir**: Box nothing for a match whose value is discarded
- Read a boxed union's field and tag where they are
- Read a union field through a nullable record as a view
- Store a flag into a map of flags without boxing it
- **runtime**: Give back the source string when a transform leaves it unchanged
- **runtime**: MatchPath allocates on a match only

### Refactor

- Use contains for a flag test in the vulkan example
## [2.1.0](https://github.com/Lin-Language/Lin/compare/v2.0.3...v2.1.0) - 2026-12-24

2.1.0 is mostly about correctness and speed. Many cases where a write was silently lost, a value was read as the wrong type, or a program crashed are fixed. Some programs that 2.0.3 accepted are now refused, or stop with an error: see "What you may have to change".

### What's new

- `pop`, `removeAt` and `insertAt` in `std/array` change a list in place. `pop` and `removeAt` return the removed item, or `null` if there is none.

  ```lin
  val xs = [1, 3]
  xs.insertAt(1, 2)   // xs is [1, 2, 3]
  ```

- `tryMap` in `std/iter` is `map` for a function that can fail. It stops at the first error and returns it. Build the error with `error("...")`.

  ```lin
  val stops = ids.tryMap(id => if id < 0 then error("bad id") else load(id))   // Stop[] | Error
  ```

- `contains` in `std/array` tells whether a list holds a value.
- `flatten` and `findMap` work on streams, and `while` over a stream no longer stops the compiler.
- `match` and `is` work on list and map types written out, such as `is Int32[]`.
- `lin run` now says when a program was killed, for example `the program crashed: segmentation fault (signal 11)`.
- The compiler warns when data from `readJson`, `fetchJson` and similar is tested with `is` for a float type.

### Fixed

- `args()` returns the command line in programs built with the bundled toolchain (an installed Lin on Linux). It was always empty.
- Functions of the same name in different modules are kept apart. Before, a program could call the wrong one, crash or fail to link, and a module could not export a function with the name of one it imports. A constant shared between modules that import each other keeps its declared type.
- Records whose types refer to each other are stored the same way however the type is written, so a change made through a list, map or field reaches the original record. This includes a record stored in a map whose values are of the record's own type: before, later writes to it were lost.
- A value written into a nested record that was stored through `AnyVal` now reaches the record. Before, the write could be lost.
- A typed list or map stored in an `AnyVal` keeps its element type: adding a value of another type stops with an error instead of storing something else.
- Printing or converting to JSON a value that contains itself gives an error instead of a crash.
- Destructuring a field that holds a record of a self-referring type (`val { g } = h`) no longer leaks memory.
- `lin fmt` keeps brackets that matter, in types such as `((Int32) => Null) | Null` and `(A | B) & C`, and around functions and conditions. Before, it could change what a program means or write code that doesn't parse.

### What you may have to change

**An operator can't end a line.** Before, an indented next line was ignored. Only `&&` and `||` may start a continuation line, and none may end one.

```lin
val same = price ==    // error: `==` ends the line, so it has no right-hand side
  tax
```

**A write that would only reach a copy is refused** in more places. Here `set` would change a list copied from the tuple; before, the write was silently lost.

```lin
val set = (l: Int32[]) => l[0] = 9
val t: [Int32, Int32] = [1, 2]
set(t)    // error: the write would not reach `t`
```

**`AnyVal` must be checked before it is used as a nested list**, as it already had to be before use as a record. Use `if v is T` or `T.fromJson(v)`.

```lin
val cfg: AnyVal = [[1]]
val rows: Int32[][] = cfg    // error: expected Int32[][], got AnyVal
```

**An `AnyVal` can't be called.**

```lin
val f: AnyVal = 1
f()    // error: cannot call non-function type AnyVal
```

**`is` on a list or tuple type checks every element.** Before, any list passed.

```lin
type Ints = Int32[]
val a: AnyVal = ["a"]
print(a is Ints)    // false
```

**A parameter with no type takes it from the first use.**

```lin
val show = (x) => print(x)
show(1)
show(2.5)    // error: `x` took its type, Int32, from its first use
```

**Ordering an `AnyVal` needs two numbers or two strings.**

```lin
val o: AnyVal = {}
print(o["missing"] < 5)    // runtime error: cannot order Null against Int32
```

**A function that uses a module-level `var` can't run on another thread**, even when it gets there through another name.

```lin
var n = 0
val bump = () => n = n + 1
val t = bump
t.async()    // error: uses module-level `var n`, which every thread shares
```

**Each step of a list chain finishes before the next starts**, when the order can be seen.

```lin
val step = (name: String, x: Int32): Int32 =>
  print("${name} ${x}")
  return x

[1, 2].map(x => step("a", x)).map(x => step("b", x))
// a 1, a 2, b 1, b 2   (before: a 1, b 1, a 2, b 2)
```

**A record keeps its own field order, and is shared rather than copied**, so writes through another name now reach it.

```lin
val a = { "y": 2, "x": 1 }
val p: { "x": Int32, "y": Int32 } = a
p["x"] = 9
print(a)    // {"y": 2, "x": 9}   (before: {"y": 2, "x": 1})
```

**`concat` of two lists of one type now has that type**, not `AnyVal`.

```lin
import { concat } from "std/iter"

val r = [1].concat([2])
val s: String = r    // error: expected String, got Int32[]
```

**A write that may be silently lost is now reported.** A value of a tagged union that was tested to be one record type, and then handed through a call (`map`, `filter`, `reduce`, a generic function, a closure), may be a copy. Writing to what comes back may change only the copy. The compiler now warns about it; the program still builds and behaves as before. Write through the name you tested, or make your own copy with `{ ...value }`. A write the compiler can see is certainly lost is still an error. The compiler also warns when a record is copied into a list or map of a tagged union and then written to through its old name, because the copy doesn't change.

```lin
type L = { "k": "l", "n": Int32 }
type R = { "k": "r", "u": Int32 }

val go = (g: L | R) =>
  match g
    is R =>
      val e = [g].map(x => x)
      e[0]["u"] = 2    // warning: this write may go to a copy
    else => print("l")
```

Smaller changes:

- A list of records that refer to each other refuses `null` or a record of the wrong shape added through `AnyVal`, as other lists of records do. Before, it was accepted and read back as 0.
- `datetime.parseIso` reads `.5` as 500 ms (before: 5 ms).
- `std/csv` `stringifyRecords` now uses the `columns` option, which had no effect before.
- `unique` compares values, like `==`, rather than printed text.
- A `slice` that starts before the beginning of a list starts at 0 (before: an empty list).
- A value converted to a literal type such as `"a" | "b"` is checked when the program runs.
- Storing a value of the wrong type through an `AnyVal` name stops the program, instead of storing something else.
- What `is` proves under `&&`, `||` or in a `match` arm no longer applies afterwards.
- Writing to what `fromJson` returns no longer changes the value it was decoded from.
- A generic function that receives an `AnyVal` as its type `T` checks it when the program runs.
- A function that takes or returns a record, stored where a wider record type is expected, converts the record instead of losing or gaining values.

### Faster

The RAPTOR benchmark, which loads the national rail timetable and plans journeys, takes 2.7 s instead of 4.1 s: twice as fast to load and prepare, and 15% faster to query.

- Building a string by appending to it takes linear time instead of copying it at every step.
- List chains (`map`, `filter`, `reduce`, `flatMap`, `zip`, `some`, `find`) mostly run as one loop without building the lists in between. Examples: `flatMap().reduce()` 78 ms to 2 ms; `zip().map().sum()` 85 ms to 1.4 ms.
- Sorting by a whole-number key is faster, `sortBy` followed by `take` only sorts what it needs, and searching number lists is much faster.
- Maps: reading then writing the same key looks it up once, and counting in maps inside maps runs 35% fewer instructions.
- Strings: indexing non-ASCII text is no longer quadratic; `contains`, `indexOf`, `replace`, `padStart` and regular expressions are faster. Loops over a range that read a string with `charCode(i)` or `at(i)` are four to five times cheaper for plain ASCII, and `contains` and `indexOf` on short text take about 40% less time.
- `fromJson` decodes into typed records; 2.0.3 converted the data again on every use.
- Parsed objects with many fields are looked up through an index.
- `toString`, `toJson`, `std/time` and CSV writing are faster, and streaming lines of a file is about five times faster.
- Loading a large CSV file with `recordRows` takes about 40% fewer instructions.
- Type-checking programs with types that refer to each other is much faster (one real program: 58 s to 0.4 s).
- Recursive functions and functions passed a capturing lambda are compiled more tightly.
- Very long functions build faster: one with 400 record statements takes 1.6 s instead of 5.2 s.

### Bug Fixes

- Count the iterations of a stepped range so it cannot overflow
- Pack tuples of one numeric type so they read as T[] (#1057)
- Drop a branch's val bindings when the branch is lowered
- Release the box of a record or sum returned by a function value
- Box a sum value passed from a combinator to a function value
- Free the string builder of map().join() when a fault unwinds the loop
- Build the stepped range test only on Linux
- Narrow a module-level value where a function reads it
- Is on a list or tuple type checks its elements
- Store a narrowed number list packed, in place
- Leave the AnyVal coercion boundary converting to a copy
- Leave coercion of an un-narrowed AnyVal as it was
- Never rewrite or fault on a list shared between threads
- Pack a frozen list of floats before threads can read it
- Keep record lists stored tagged readable by the array forms
- Release a merged boxed value when a fault unwinds the frame
- Build a list literal argument at the parameter's element width
- Release a retaining record box and a branch's copied box on a fault
- Check a sole list member's literal once, not twice per level of nesting
- Carry a directly called reducer's result to the next step
- Hold sum type results of reduce and find as sum nodes in generic wrappers
- Release an accumulator released under another name when a fault unwinds
- Do not box the initial null of a find that carries a box
- Give concat no array form
- Read parsed records as maps and shared number lists correctly after `is`
- Refuse an AnyVal where a list in the expected type would not be converted
- Type concat of two lists of one element type as a list of it
- Accept an AnyVal proven by an is test where its lists are wanted
- Release the value a record array converts on set
- Check callback parameters inferred from an AnyVal element
- Leave uninferred what an unsolved callback parameter or an empty literal cannot type
- Look for later reads of an appended string from the box it came from
- Register overloaded imports when the language server checks imports of imports and stdlib modules
- Check a tuple literal against a generic's own type parameter
- Print the bounds-check total only under LIN_DEBUG_BOUNDS
- Let a closure capture a shared var cell without owning it, in the exact verifier
- Check a tuple literal against a generic's type parameter in every position
- Release the record a destructure projects out of an unsealed object
- Pass an AnyVal proven by if ... is as a record or map
- Type a callback over a stream from the stream's element
- Print the bounds-check total only under LIN_DEBUG_BOUNDS
- Type a destructured inline record parameter by the record it declares
- Build fromJson results in the target type's storage
- Give the typed decode helpers names no other runtime call uses
- Lay out typed fromJson results with the erased types
- Keep a record reached through an inline or generic record parameter shared
- Keep writes to lists of records narrowed with is
- Share a nested record only where the destination types it as that record
- Give a callback after a fused filter the position it sees
- Count only where a callback reads its index
- Keep a literal argument's records without checking it twice
- Fault when a store through AnyVal holds a number the slot cannot (#1084)
- Check and convert stores made through an AnyVal name for a typed container (#1082)
- Stamp a shape only where one constrains the elements
- Leave a list literal made as an AnyVal without an element type
- Keep the element check out of the runtime's own map stores
- Keep a record shared where its layout already matches
- Convert a list in place when it is stored into typed record lists
- Build the typed layout of every container in a narrowed value that typed code reads
- Write a whole-number key through AnyVal to whatever the value holds
- Give a literal made as an AnyVal no element or field types at any depth
- Share the record passed to a generic inline record parameter
- Compile mutual and swapping recursion through generic record parameters
- Flatten a typed stream, and do not repeat a failed proven-argument retry at every level
- Keep the new stream overloads mockable and away from dynamic arguments
- Refuse a list pushed or set into a list that cannot hold it
- Keep a multi-arm match off one line when formatting
- Fill a local function's default parameters through adapters that share its captures
- Judge a user generic's writes as specialised when another argument widens its element type
- Type an empty list beside a list of a type parameter as that list
- Release the map an open record read out of a map is unboxed into
- Call a local function with omitted arguments from its own body through its default adapters
- Release the array of records a destructure projects out of an unsealed object
- Accept an optional value pushed into a list of its type
- Read a destructured record parameter field at its declared type
- Pass a load Error through fromJson and name fromJson where AnyVal is refused
- Keep statements after an if that opens an inline else block in the block
- A stream result is never its argument's box
- `is Stream` tests the stream tag, not null's
- Choose the stream form at run time where a source may be a stream
- Concat with a stream on either side
- Keep a nested record of a record parameter shared through a local
- Lay record fields out by alignment and name, not declaration order
- A reordered record keeps its identity through lists, freezing and dynamic boundaries
- An integer-literal field is as wide as the integer that stores it
- Rebuild a list of wider records that reaches a narrower list type behind a union
- Refuse an unchecked AnyVal for a union that holds a record
- Decode one-pass values as below the root
- Read a sort comparator's records in place only from a packed list
- Refuse a possibly-null value stored in a list or map that cannot hold null
- Check an AnyVal stored in a typed list by a call
- Check an AnyVal stored into a list of a type parameter by index
- Check function-typed fields in is tests, and refuse a test that cannot prove a signature
- Tell different handle kinds apart in an is test
- Check every element when an AnyVal is converted to a list or tuple
- Project a packed record list of another layout held as an AnyVal
- Hold an integer literal type to its value in fromJson, is and match
- Test a packed list's layout only where the check converted an AnyVal
- Check or refuse an AnyVal that a sibling branch or literal would type
- Take an AnyVal in a branch where kind-checking it, or the place itself, would
- Copy a list stamped with an element type before appending to it
- Read a list's record descriptor only where it has one before extending it in place
- Add up a flatMap chain or a filtered float chain from the finished list
- Refuse every route by which a function becomes an AnyVal
- **time**: FromIso no longer crashes on non-ASCII text, toIso is right before 1970
- **time**: Declare lin_time_parse C-unwind
- **run**: Report the signal that killed the program (#1111)
- Refuse a widening generic passed as a value where it would take a function
- Bind a sum field with the type of the variant the pattern selected
- **datetime**: ParseIso and parseIsoTime read a fraction of a second as fromIso does
- Compare and hash records in unions, field orders and maps alike
- Check a cursor's position before decoding from it
- Keep a function that reaches a module var on its own thread
- Rename no unbound closure globals; give test closures the full layout
- Mark the synthesised fold function as not thread-bound
- Refuse a var-reaching function picked from a list or record at runtime
- Free a stream callback's boxed position
- Run each step of a combinator chain before the next when their order shows (#1138)
- Pass the terminal effects when folding sum and product into a chain
- Strip only the coercion to AnyVal from a toString argument
- **csv**: StringifyRecords writes the columns option
- Fold a stream into an AnyVal, union or sum accumulator
- Check every element of an AnyVal that a call stores
- Type the result of an AnyVal call as AnyVal, so it is checked where it is used
- Check an AnyVal passed for a type parameter that is already fixed
- Give a read through a recursive sum's self-reference the sum's own type
- Select a union member by an integer-literal tag
- Mock the overloads of an export that a replace body fits, and call a mocked sum after a chain (#1181)
- Report a replace body's own errors, and roll back a failed overload attempt (#1181)
- Release the request object after a serve handler, and map regex findAll offsets in one pass
- Keep tagged and untagged union members selectable after combining record-literal selection
- Extend a sum list in place without box-pinning the new node
- A tail call to another specialisation calls it instead of jumping back
- Child lists of a recursive sum are one list wherever they are read
- Free the box a nested pattern read makes off a sum value
- Bind a nested pattern on a recursive child from the child's node
- Give a computed-key record read the representation and ownership of its result type
- A write through a nested record of an inline record parameter reaches the caller or is refused
- Name the binding that keeps a copy of a nested record
- Say what the suggested binding keeps
- Keep the written value's representation and reference right through an AnyVal receiver
- **check**: Let an argument fix a type parameter over the expected union
- Run a `match` arm's `is` test on a value held as a raw record
- Parse a list or map type written out after is
- Say that a sum-typed field cannot be written through an AnyVal value either
- Build an object literal as the union member it fits
- Share a record with every union and every place typed as one
- Keep sharing a record with extra fields, and refuse every lost write
- Share a record stored into an AnyVal container
- Check the values in a generic `is T` that specialises to a map
- Keep sharing a record with a union whatever its members say about the fields
- **check**: Refuse a lost write wherever a record is copied into a union, and none where a field holds it
- Apply a generic replace body to the overloads its instances fit
- **check**: Let a literal seed fix a type parameter over the expected union
- **check**: Retry a callback whose result the expected union's hint does not take
- Fault a write to a record copied out of a list narrowed by is
- Free a read-only record with its allocated size
- Fault a write to a union value copied out of parsed data
- Box a record bound as T | Null as a record when it is stored dynamically
- Capture the pair components in functions nested in a zip callback
- Test and convert `is T` in a generic as the type it is instantiated at (#1205)
- Keep a write to a union value read from a map or tuple
- **check**: Let a literal seed take the wider type its callback returns
- **check**: Report a callback's own mistake when neither typing of it fits
- Read a record in place only while its list slot cannot change
- Share a record given beside a spread or under a computed key
- A generic record wrapper holds the record it is given
- Follow a narrowed sum node in the exact ownership verifier
- **check**: Say that a callback returns another type than the running value
- Check an AnyVal met with a type parameter (#1209)
- Convert a proven list of records where it goes into a union (#1208)
- Check every kind of target an AnyVal is converted to for a type parameter (#1209)
- Has compares literals and tests type patterns, as an expression and as a match arm
- Compile a merge of only null constants
- Compare an AnyVal without converting it, and report a mismatched one at its argument
- Let a library function read an AnyVal of another kind as empty
- Keep concat of two AnyVals, and document which AnyVal arguments are checked
- Keep the answers AnyVal call results gave, accept whole floats as integers, and check concat's AnyVal sources
- Fault when an AnyVal ordering compares kinds that have no order
- Search keys in sortBy's order, answer false for NaN in a union, and name the BigInt comparisons
- Check the keys an AnyVal call result gives omit
- Check literal types when an AnyVal is converted or a type parameter is tested (#1216)
- Store a record literal in a union tuple position as the union (#1217)
- Keep a union node stored by set or push on a nested list (#1219)
- Count an arm for a literal as covering that member of a union (#1221)
- Accept a literal argument for a union that holds its literal type (#1222)
- Check a field written beside a spread against the expected field type
- Check a nested literal beside a spread once per level
- Find the overload that holds a literal argument (#1226)
- Narrow an index place after the paths that leave it non-null meet
- Read a narrowed union map entry as it is stored, then convert it
- Read a sum variant's recursive field at that variant's own offset
- Read the tag of a tagged union from the node's tag
- Pass a value an `is` test narrowed as that type, and write through it
- Store through fields read from recursive unions and records with the right layout
- A write through a record read from a recursive union or record reaches it
- A recursive union stored into a union field keeps its tag, and reading a map-backed record does not leak it
- Unique keeps one of each set of elements == calls equal
- Unique set names that the unwind check mistook; update IR snapshots and the array reference
- A function passed by value to a reader of a slice view counts as called; merge batch 17
- Type a callback's list as a pair where the generic callee wants pairs
- A record put into a union with a member of its own type is shared in every place it flows
- The union of a record with itself is not a union a record is shared into
- Report an unannotated parameter that arithmetic cannot type (#1229)
- Say where an unannotated parameter got its type, and type it soundly (#1229)
- Copy a list or map declared wider than the `is` test asks for (#1208)
- Share a container only where its shape proves it takes no more than the target (#1208)
- Keep parsed data shared, and narrow tuples and typed records seen as maps (#1208)
- Tell a parsed record from a declared one by its field shapes when narrowing (#1208)
- Share a container at its declared type, and refuse every write to a copy an is test made (#1208)
- Leave implicit conversions reading values as before (#1208)
- Copy a tested tuple holding a record declared wider (#1208)
- A partially applied function has callers no call instruction shows
- Hold an imported module's var while a callback from another module writes it (#1234)
- Give callbacks and branches the pair hint, and say what to declare a list val as
- A record returned through a recursive call is not a copy
- Test the fields as well as the tag when `is` names narrower ones
- Name the arities a function parameter accepts
- A failed declaration still binds its names, and check chains of up to eight passes
- A function whose signature names an unknown type reports nothing further at its calls
- Copy a tuple converted from AnyVal unless it was declared with that type (#1236)
- Say why a read-only copy refuses a write (#1208)
- Copy a record an is test narrows unless it was declared with that type (#1237)
- Keep parsed records and number tuples as storage a narrowing may reshape (#1236, #1237)
- A write lost through a function value that can be traced is refused
- Destructuring a value that cannot hold the pattern is a type error
- Copy a list converted from AnyVal that was declared to hold more (#1240)
- Asking for the checked map writers twice no longer renames them twice
- Keep a member that a narrower `is` test can fail on
- Read a narrowed union member from a copy at the tested type
- Leave a boxed union of records shared when an arm narrows it
- Write a field through a narrowed name into the value itself
- Refuse a write through a binding annotated with the narrowed type
- Filling a list with a null record leaves its slots null
- Give a field of an AnyVal proven by an is test its declared type
- A Boolean[] viewed as AnyVal takes no other value, and is not packed by a store through that view (#1249)
- Reading a T that its type argument cannot take is dynamic, not an internal error (#1241)
- Still evaluate the operand of a type test that a specialisation rules out (#1241)
- Share a recursive value declared with exactly the type narrowed to (#1237)
- Make the copy of a tuple converted from AnyVal read-only (#1236)
- Share a record held as a map only when it was declared as the type tested (#1236)
- Convert a record list declared with other field types into a read-only copy (#1242)
- Stamp a map record's declared type only where it becomes an AnyVal
- Box a nullable record converted into a wider union field
- Copy a map-held record converted to other field types
- Refuse a wider write through an is name on a type recursive through a list
- Read a narrowed sum and convert it to a nullable variant without reading it as something else
- Refuse a type that unfolds past a size limit instead of using all memory
- Raise the type size limit so that only a type that would exhaust memory is refused
- Say what to do about a type that is too large to check
- A wider union or AnyVal holds a sum's own node, not a copy of it
- A var captured through nested closures is shared, not cloned as a value
- Take a field read from a type parameter at the type it is given
- Check a write into a T against what T was instantiated with
- A sum field takes any value of its sum written dynamically, and a sum node is boxed for a dynamic write
- A list or field of a recursive record holds a value however the type is spelled (#1266)
- Convert a narrowed nullable record bound to another record type
- Keep every field of a sum variant converted into its sum
- A record written under one spelling of its type is not immutable under another
- A literal in a recursive record slot is built as the declared record
- A sum field read as a boxed value owns the box
- Calling an AnyVal is a compile error, and calling a non-function read from a T faults (#1245)
- Type an object rest and an AnyVal partial application that hold functions as holding them (#1245)
- Only a declared AnyVal is refused a call, and the rest of a union of records is the union of what each leaves (#1245)
- **closures**: Build a local function only once what it captures exists
- **closures**: Build a function's own closure where it uses itself as a value
- **closures**: Capture a function in the closures nested in it
- LIN_NO_AVX512 also strips GFNI and the other later AVX extensions valgrind cannot decode
- Compare types resolved, not as spelled, in the repr verifier
- Keep the sum node when a field is converted into its nullable type
- Copy a sum node converted into a sum laid out differently
- Treat two sums as unlike when an alias in one has no expansion
- Read the shape of a value typed by its recursive type's name
- Write out a recursive record's type where an assignment has narrowed its place
- Check a nested list literal against a recursive list type through its name
- A record put where a recursive type is held by name enters a box that shares it
- Bind a sub-union to the whole union without copying it
- An element with no packed layout read out of a list or tuple is owned by the read (#1283)
- **closures**: A function value fills its own defaults however it is held
- **checker**: A closure captures a name an is test has proven
- **checker**: A name bound to a tested AnyVal keeps the proof
- **closures**: Print the missing-argument fault's prefix once
- Resolve recursive record fields with the literal types the program is lowered with
- Copy between recursive records whose declarations differ only in literal types
- A list converted while its record is converted is owned by the new record (#1276)
- FromJson and record layouts resolve a recursive type named inside an inline record (#1271)
- A recursive record with a literal field keeps one layout however its type is spelled (#1271)
- Take the record registry as it stands for a named field's layout (#1271)
- Check a store through AnyVal against the slot's declared type
- Build a literal in a nullable tagged union slot as the union's node
- Give a record converted into another sum layout nodes it can write
- Copy a sum that contains itself once into another layout
- An is arm covers a recursive record member of any union
- Remember the pairs met when comparing recursive types (#1293)
- A chain link's successors see what ran after its null test
- A tuple stored under a list type is a new list (#1298)
- Keep phi uses on later edges live in the exact ownership verifier
- Count the accumulator a stream reduce consumes in the exact ownership verifier
- Compare spelled-out types pair by pair (#1304)
- Copy a map-held record converted into a record with other field types
- Name the differing field where a call would write to a copy, and suggest a parameter type that shares
- Copy a record that holds itself as a graph, and hold a tagged union inside it to the new type
- Copy a sum field of a copied record into the target's layout
- Build a literal in an inline record's tagged union field as the union's node
- Keep the record copier's copies in the conversion's shared table
- Give a slot that types a record's fields differently a copy of it
- Check a value written through AnyVal all the way into a recursive type (#1307)
- Hold a value written into a recursive slot to the AnyVal conversion rule
- Re-project the nullable records inside a record of another layout
- Build a literal in an inline record's tagged union field as the union's node
- A tuple written into a list element, field or entry is a new list (#1298)
- A tuple returned or stored in a union becomes the list that accepts it (#1298)
- Hold a write through AnyVal to a single literal type in a record, list or map
- A record written inline or inferred, holding a recursive value, checks writes through AnyVal (#1291)
- Keep a record that refers to a boxed record by name boxed, whichever is declared first
- Convert whole floats and self-referencing tuple positions, and say what a refused field takes
- See writes through a direct call of a closure in the immutability inference
- Keep the type of a diverging body when no tuple tail is converted
- Warn where a call may copy a record out of a union holding a sum and more
- Do not hold a literal's inferred type against later writes through AnyVal
- Warn, not refuse, a write to a record narrowed from a nullable sum
- Keep the shape of a record that contains itself where it is re-projected
- Copy what passes through a function value taken at other field types
- Re-project the nullable records inside a record of another layout
- Unfold mutually recursive types from one-level bodies, never from unfolded ones (#1252)
- Keep unresolved names Named and write union members out when unfolding one-level bodies (#1252)
- Give a recursive record type one spelling and share records that hold one (#1252, #1272)
- Allow a generic type before its declaration and name a generic type that refers to itself (#1296)
- Write out the record a sum's variant holds wherever the sum is unfolded (#1252)
- A tuple written into a list element, field or entry is a new list (#1298)
- A tuple returned or stored in a union becomes the list that accepts it (#1298)
- Hold a write through AnyVal to a single literal type in a record, list or map
- A record written inline or inferred, holding a recursive value, checks writes through AnyVal (#1291)
- Keep a record that refers to a boxed record by name boxed, whichever is declared first
- Convert whole floats and self-referencing tuple positions, and say what a refused field takes
- See writes through a direct call of a closure in the immutability inference
- Keep one layout for a mutually recursive record, so storing one shares it
- Compare record layouts outside the registry borrow
- Keep the type of a diverging body when no tuple tail is converted
- Warn where a call may copy a record out of a union holding a sum and more
- Do not hold a literal's inferred type against later writes through AnyVal
- Warn, not refuse, a write to a record narrowed from a nullable sum
- Keep a recursive union boxed where the records it recurses through are declared after it
- Read a field of a narrowed nullable sum inside a closure
- A tuple of mixed or narrower types is stored under a wider list type as a copy (#1300)
- Convert whole floats and other numbers stored into a flat list through AnyVal
- Share a record whose type differs only in the order of a union's members (#1320)
- Pair union members without comparing every candidate inside
- Refuse binding a writing function to a type that takes a narrower record (#1306)
- A write through any AnyVal name ends a narrowing it may break (#1302)
- A nested literal takes a self-referencing tuple type (#1301)
- Say a sum parameter stores its own copy when refusing a binding
- A tuple passed to a list parameter keeps its fixed length (#1298)
- Give a packed sum entering a slot of other field types a node of its own
- Give every copy of a packed sum at other field types a node of its own
- Keep a node copied into a slot of its own writable
- **runtime**: Take the front count along when a list adopts another's contents
- A generic call takes a tested sum variable as its variant
- Ask for a sum's tested variant only where something besides the variable can
- Walk a deep or self-holding value without overflowing the stack (#1313, #1318)
- Rename the side stack's constructor out of the unwind scan's way
- Do not hold a thread's first checked value as one met in a cycle
- Copy nothing where every value of the slot's type is one of the value's
- A write to a record copied for an untraced function value faults
- Fault on writes to sum copies made for function values, and refuse them in converting lambdas
- A copy with its source's fields, passed to a function that never writes it, is its holder's own
- A write in a lambda over a union narrowed to a member is a warning, not an error
- Do not retain the list a record copy converts from a differently spelled element type
- One answer to whether a sum is packed, for checks, lowering and code generation
- Ask where lowering stores a sum, not how the checker types it
- A list literal through a generic call takes the expected element type (#1321)
- A callee result that holds an argument is not the argument (#1330)
- Only a list a callee makes around an argument holds it apart (#1330)
- Keep what earlier tests leave of a union, and say how to keep a tested field read
- Narrow to the members two tests share only where the others cannot pass them
- Keep what failed type tests ruled out when conditions combine them
- Store a sum's node, not a copy of the tested variant, where the slot can hold it
- A record written only through a function value is not frozen
- A write through a record type counts against every sum whose node it may be, and back (#1342)
- **ir**: Trust a list's length only where no other name can resize it
- **ir**: Treat a function as an allocation wrapper only when every exit returns the allocation
- A closure reads a narrowed sum variant at the stored type without a null arm (#1329)
- A generic call given two variants of a sum takes the sum (#1326)
- Convert the lists concat joins into a list of other field types
- Copy a tuple once where its records are laid out differently
- Share a tuple's records where only a literal type differs
- Say how to share a tuple whose write would be lost
- Serialize module signatures in name order, so unchanged modules hit the cache
- Remove old module cache entries (#1348)
- Leave links alone when removing cache entries, and write a signature once
- Convert a whole float written through AnyVal into a recursive slot (#1311)
- Walk each shared value of a check once, so a store or test of a cyclic value ends
- A literal that several records of a union could be takes the types they declare (#1322)
- Check writes into unnamed and literal-typed fields again (#1291, #1290)
- An inferred null or empty field binds no later write (#1291)
- Check each nested literal once, and fault a value a record field cannot hold (#1322, #1291, #1350)
- Check a literal only one record can be as that record (#1322)
- **ir**: Return nothing from the copy of a function whose result is not read
- A literal takes the types of the record that holds the other records' literals (#1322)
- **ir**: Give a null bound to a nullable record the slot's type
- A binary operator ending a line is a parse error, not a null right-hand side (#1358)
- Release the frames of a fault that std/test catches (#1316)
- Release a faulted test's frames only in a sanitiser build, keeping test builds as fast (#1316)
- Fault a read by a key outside its literal type where the record has no null to give
- A missing key faults only where the result type certainly holds no null
- Hold a packed record list written through AnyVal to the slot's element type (#1355)
- Convert a shared part once when a store converts, and name the part that is not of the type (#1311)
- Drop widening conversions from unread-result copies; no line advice for an operator at end of input
- Warn of a write to a narrowed variant that came through a call
- Follow a narrowed copy out of the calls that hand it on
- Convert a function stored where a function of a wider type goes
- Copy a record held as a map wherever a field is widened, and convert a concat argument
- Share a field whose two types are one shape spelled two ways
- Copy a sum converted to a union that widens a field of one of its variants
- **ir**: Only test a string before a loop where its variable holds one
- Fault walks over a value that contains itself (#1339)
- Make the maps of a stored recursive record list records, so typed writes reach them (#1361)
- Settle optional record lists too, before their elements are checked (#1361)
- Warn, rather than refuse, where a write is only possibly lost
- Stamp a typed list or map written straight into a dynamic field, entry or element (#1367)
- Args() is empty in programs built with the bundled toolchain
- Lin fmt drops brackets that matter
- Keep each module's functions apart from the others' of the same name
- Give one record one layout however its type is spelled
- Key codegen caches on the one spelling of a type
- Keep a sum's layout key as it was
- A record is written out only if its field types are the declared ones
- Build a list in a record field under the field's declared element type
- Accept a nested variant literal when the union is declared first
- Give a recursive union one spelling however often it is expanded
- An imported recursive record keeps its name when expanded again
- Keep a write to a union of records that differ only in literal types
- Pack a record naming another record alike however the name is spelled
- Stop a local function named like a module symbol taking that function's place
- Borrow record pointers only in the arm that tested for them
- Keep the retain that pays for a phi edge or a loop body's take
- Keep a pair wherever anything between takes the value, under any name
- A record stored in a map is shared when the value type is its name
- Warn of a write to a record that was copied into a tagged union
- Walk no body more than twice when looking for writes to copied records
- Build the values of a map of recursive records as a record list
- Write each map value into the caller's own storage
- Release a record field that destructuring reads out of a map
- Keep a joined value's box on the heap when it may be handed on
- Release a sum field that destructuring reads

### Documentation

- **bench**: Refresh the cross-language results for 2026-12-22
- Say that a narrow packed list truncates a wide integer
- Update the get-then-set fusion timing
- Point the append pass at the strings catalogue
- Regenerate the stdlib page for concat
- **bench**: Refresh the cross-language results for 2026-12-23
- Stores through an AnyVal name
- Correct the Lin guide on return, while, if and match
- Describe return in the Lin guide's introduction
- Match the benchmark README to the Lin sources
- Note that the Lin RAPTOR port sorts trips with sortBy
- The cost of checking an AnyVal conversion
- Separate two paragraphs
- Record the list copy, search and sum-fusion speed-ups
- Record in-place list and map growth and the memory measurements
- **spec**: Say what ...others holds in an object pattern
- A tail call jumps only to the function itself
- Record the map slot-index layout as measured and not built
- Leave CLAUDE.md as it is on master
- Say when a record is read in place
- Record what get-or-create costs in lookups
- Union list elements read into the stack
- Union list read costs
- Map and tuple union reads
- Say that toInt32 of a Float64 clamps rather than faults
- Record the borrowed join of two fields as not worth building
- **spec**: A function value carries its own defaults
- One spelling per recursive type, sums apart (#1252, #1272)
- Where a recursive record is written out
- Say when a recursive union is a packed sum
- Setting a new string's ASCII state costs a full hash
- Faster list growth, measured and not built
- Record the lists snapshot rise and why closure fields are not borrowed
- Record the lists snapshot rise and why closure fields are not borrowed
- Say what may run while a chain value stays borrowed
- Lin and Rust benchmark results of 24 December
- How to see that a benchmark run stalled on huge pages
- Record why a non-scalar map stage is not fused
- The records timing difference is not in the generated loop
- Common iteration patterns for the Lin engineer agent
- Benchmark results of Lin 2.1.0

### Features

- Warn when parsed data is tested with is for a float
- Type a function's unannotated parameters from its uses, and check its body with them (#1229)
- Advise on common mistakes: missing imports, swapped arguments, type names, fields, null and more
- **stdlib**: Pop, removeAt and insertAt on lists
- Add contains to std/array and tryMap to std/iter

### Other

- Cover the if form
- Merge commit '23e4c7174f24561657d2ba45e3f7587db58594dc' into fix/is-record-lists

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge commit '2814ff18' into HEAD

# Conflicts:
#	benchmarks/ir-snapshots/micro_sort_strings.txt
#	crates/lin/tests/integration_topics/arrays.rs
- Merge commit 'd79cab16' into HEAD
- Merge commit '8439c97c' into fix/1082-anyval-stores
- Stream combinators
- Merge the fromJson error changes (#1124)
- Write analytics in current idiom
- Write async_io in current idiom
- Write binarytrees in current idiom
- Write bytecode in current idiom
- Write closures in current idiom
- Write csvparse in current idiom
- Write dijkstra in current idiom
- Write hashjoin in current idiom
- Write interp in current idiom
- Write knucleotide in current idiom
- Write nbody in current idiom
- Write optres in current idiom
- Write parallel in current idiom
- Write pipeline in current idiom
- Write records in current idiom
- Write recursion in current idiom
- Write revcomp in current idiom
- Sort raptor trips by key when building indexes
- Build the Rust RAPTOR for the host CPU
- Merge commit '885eb0487' into fix/1135-nested-local-write

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '039b717b' into fix/1114-reordered-record-layout
- Merge commit '885eb0487' into fix/1125-union-anyval
- Merge commit '885eb0487' into perf/decode-strings
- Merge commit 'edd54a70' into fix/refuse-null-stores
- Merge commit '885eb0487' into fix/1133-anyval-checked

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge commit '34f4cf72fc6008d919081149df4ebf5da913a0c4' into fix/1133-anyval-checked

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge master
- Merge perf/in-place-accumulators into perf/lists-gap
- Merge commit '9e2de126f' into fix/1114-reordered-record-layout
- Merge commit '80aa1136e2908e38a61b6aaece960f4e787594d7' into batch/1
- Merge commit 'e1ee2f2c2fe40d6476d93357f623f4d72126a36b' into batch/1
- Merge commit '1ada9fb8961114759dd7324d8687aa8575bd96d2' into batch/1
- Merge commit 'b7247fb72684cd425d9e6333515b436cd35ad1ef' into batch/2b
- Merge commit '0b729cce5353c1783a3f4a3d8d71126f5bcb141f' into batch/2b
- Merge commit '13fd6cb3d60784d13d38ebb001e220d0d06d03d1' into batch/2b

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	docs/PERFORMANCE.md
- Merge commit '2a2d5706dd1ae5ac0aef43572e3865e6f12f8206' into batch/2b
- Merge commit 'a21bdc5e1' into fix/1152-with-batch-2

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	crates/lin/tests/integration_topics/records.rs
- Merge commit 'f6a782ad81aa93c1a2a36c993e9bade3b8ab703c' into batch/3
- Merge commit 'f43aec9fb180e1390e3620a562e837af88f6d92d' into batch/3
- Merge commit '9e2de126f' into perf/sort-and-streams
- Merge commit 'b997665f70fb6714fa385a24afa1ea88d5e72707' into batch/3

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	docs/PERFORMANCE.md
- Merge commit '9e2de126f' into fix/chain-order-1138
- Merge commit 'd9cb206fcd18df3d6adff38fe3a11a195efb34b6' into batch/3
- Merge commit 'bebf77a2b7c1261abf6624854ad9a7be4d97cacd' into batch/3
- Merge commit 'c738c18246f5d02ebd5f8b7dd4ca5cab6be94415' into batch/4
- Merge commit '762f5cb21fb8c39df0e57965c3ab1b16953ba5fa' into batch/4

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '332d761e0e0424f3214b7cd80644729574121b7a' into batch/4

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_anon_layout_spec.txt
#	benchmarks/ir-snapshots/micro_push_record.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sort_strings.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_url.txt
#	benchmarks/ir-snapshots/micro_unique_records.txt
#	benchmarks/ir-snapshots/record_nullable_fields.txt
- Merge commit 'aa67da7d10dfeae95ec8cd5287a17c0f97f2db04' into batch/4
- Merge commit '59bf79730bf27a74c578b98dfe4042f08fbead97' into batch/5

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge perf/lists-gap and master into perf/fuse-endings
- Merge origin/master into perf/fuse-endings
- Merge perf/lists-gap into perf/fuse-endings
- Merge fix/chain-order-1138 into perf/fuse-endings
- Merge origin/master into perf/fuse-endings
- Merge commit '756e36d0bc5cbd06b7ba1889cd49ccc53c48e88a' into batch/5

# Conflicts:
#	crates/lin-ir/src/lower/call.rs
- Merge commit '68b029ab3d758bf0589d515db04dedbb64f3b18e' into batch/5
- Merge commit 'a0e8c83aca7a697b5f6d0c1bfbc6296a170964ee' into batch/6

# Conflicts:
#	crates/lin-runtime/src/string.rs
#	docs/PERFORMANCE.md
- Merge commit 'd14f2680e23865fdc015096e100c139c1edd3ce2' into batch/6

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '4b30afa3282a1ca70647233302289e5d5de1c53e' into batch/6

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge commit 'd56eed4ac2bf8dbbc4d5add54670a1b44699d231' into batch/6

# Conflicts:
#	crates/lin-check/src/checker/expr.rs
#	crates/lin/tests/integration.rs
- Merge commit 'babb3e8e9ae4115ebe5c816e15471341cc75b28b' into batch/5
- Merge origin/master into perf/fuse-endings
- Merge fix/replace-overload into perf/fuse-endings
- Merge commit '0d16eed5906290447e6d846e5cd49ace167c9325' into batch/6
- Merge commit 'e8cd6c2360440106d2e5c8c955056c96e2411455' into batch/6

# Conflicts:
#	crates/lin/tests/integration_topics/stdlib.rs
- Merge commit 'e7a82c9af0255492c891336b08190bfc1b219109' into batch/6

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge commit 'e0844c719c30287bae273c46c20e9cab4fc09b51' into batch/6
- Merge commit '7827a6672ef5f2b106b91a740e26d0035d1e69fc' into batch/7
- Merge commit 'e9ba1fe9c8bf9b8100465290ef04dd1a7657f7af' into batch/7
- Merge commit 'a8994c4ba' into batch/7
- Merge fix/int-tagged-literal
- Merge commit 'f9fb1eedb6da8a756a142a3a0d2650e85dcea3fc' into batch/7
- Merge commit '15e4809a07ff06aed2189bf791dffa439cff78c8' into batch/7
- Merge commit '028b2aefc94ee95ff1e87aadc0015df8bb198f38' into batch/8

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '610475dc83db43d150260115f375dd3afa51ef77' into batch/8
- Merge master into perf/join-replace

# Conflicts:
#	crates/lin-runtime/src/string.rs
- Merge commit 'fe9ef5c0d616a60af9f36ed4118f27583281fe6a' into batch/8
- Merge commit 'b02d82bd2cb0bd84bfcbd0a6973470cd6231f5db' into batch/8
- Merge commit '0f1642b96' into batch/11
- Merge commit '7093e00fd' into batch/11
- Merge commit 'd4523ccf8' into batch/11
- Merge anyval-record-write into batch/11
- Merge commit 'fe9ef5c0d616a60af9f36ed4118f27583281fe6a' into perf/lists-words
- Merge commit 'a2c9b77ba' into batch/11
- Merge commit 'f94d7b0bc' into batch/11
- Merge commit '1d7312a21' into batch/11
- Merge 82da2a62f into batch/11
- Merge commit '9b661ba33' into batch/11
- Merge 23c6dba6e into batch/11
- Merge 3ceebdda6 into batch/11
- Merge e3136d3938e42ce98703c2ff2586deff5b5702e0 into batch/13
- Merge commit 'da063f4ad6de8be13b4850ecdbb881df98163dea' into batch/13
- Merge 71efc38b3f6a9e05aeedfb6b97e4e351fffc8dfa into batch/13
- Merge commit '5ef1bbfc72ed999f54c7ca7e4ff2481af4d60d10' into batch/13
- Merge commit '0f1642b9697db54251f5fcb75bbc189c000b4c9e' into batch/9
- Merge commit '7093e00fd36b070c326f250455c52177868e60b5' into batch/9
- Merge commit 'd4523ccf8b6e25a7830a92ba0d613fca20327f7c' into batch/9
- Merge commit '6d94eac547c77e2289b93d309411407de5c34bf9' into perf/packed-record-any-union

# Conflicts:
#	crates/lin-ir/src/anon_safety.rs
#	crates/lin/tests/integration_topics/records.rs
- Merge commit 'e404bcd2863e64ead22c2fc5494c1967ef281101' into batch/9
- Merge commit 'd078e1f5b893926ec8f6ea140bfcd67e323c2932' into batch/9

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '61abb823c' into batch/14
- Merge commit '4a8faa12a' into batch/14
- Merge commit 'e3136d393' into fix/expected-union-inference
- Merge fix/expected-union-inference into batch/14
- Merge commit 'faf03ab95' into fix/1089-read-only-records
- Fault typed field stores into copies of parsed data
- Merge commit '1a03dedfd2c7b9e0850f19fdd597f4046f8bb570' into batch/14
- Merge perf/indexing-regex

# Conflicts:
#	crates/lin/tests/integration_topics/strings.rs
- Merge commit '062b20fd9d8a099fda74fa1cb016398c25dd6425' into batch/14
- Merge commit 'bd8512982f377338099a0eea6c80874882e00fba' into batch/14
- Merge 29b2c345104f8f171e223146d3c10a1baaf1019d into batch/14
- Merge commit 'a1fad6aafd687c9eb725bc14eee4f511cdbd9ede' into batch/14
- Merge commit '7aa7d2879' into batch/15b
- Merge commit 'c52ec85fe' into batch/15b
- Merge fix/literal-seed-widening into batch/15b
- Merge perf/cursor-step into batch/15b
- Merge commit 'f938470ad' into batch/15b
- Merge commit '5ef1bbfc7' into perf/zip-records
- Merge commit 'ba8920a87' into batch/15b
- Merge commit 'a608fe8111cbf8c4a64cd03c9d5ce2256c2a3c48' into batch/16
- Merge commit 'c52ec85fe' into fix/1204-spread-shares-records
- Merge fix/1206-exact-sum-push into batch/16
- Merge commit 'f823b3d3321afd3437e65a8b185fee616ff2d967' into batch/16
- Merge commit '3a7415abf7e99d5105628caaf668870ec479331c' into batch/16
- Merge commit '4780a927751fd82d4e396aca3792c5599dcc8197' into batch/16
- Merge commit '8e98f3baaf722a91c07476bd58c1f32ea2eb39b3' into perf/sum-has-pattern

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge commit 'e33663814c1ab3edd86f641de1ff3234f730c28c' into batch/16
- Merge commit '923385e759ccb4f73427866d48d1160ce840f692' into batch/16
- Merge fix/1207-anyval-ordering into batch/16
- Merge ece8cc03c51785ca7c70bc6f4ffd77d0bc96c4a7 into batch/17
- Merge 3fe078a55fbebc601e48882c3a90baa861caa5ac into batch/17
- Merge commit 'b24ff5a135c7a2116e4b7ef88c355b40452aafdb' into perf/borrowed-elements

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge perf/spread-record into batch/17
- Merge fix/union-shared-reads into batch/17
- Merge perf/list-find-flatmap into batch/17
- Merge commit 'fa27fd916dcc18d68fa9c4a5fdd7866f482b25fe' into batch/17
- Merge commit '8637bcfd57d83c94d946cbd807f9cc1a64472cbc' into batch/17
- Merge perf/spread-record into batch/17
- Merge commit 'af9f2ec3907ab9c6f59b7c6c8b67d6025d4f178f' into batch/17
- Merge commit 'ced5997bdd250c8c3117d4a02c6d01659165e3b0' into batch/17
- Merge commit '8e98f3baaf722a91c07476bd58c1f32ea2eb39b3' into perf/map-get-or-create
- Merge perf/map-get-or-create into batch/17
- Merge fix/1227-sum-child-offset into batch/17
- Merge commit '7739b771892601deb6a2a48cb09d5ee2b62b39bf' into batch/17
- Merge commit '61abb823c' into fix/narrowed-variant-args

# Conflicts:
#	crates/lin-ir/src/container_safety.rs
#	crates/lin/tests/integration.rs
- Merge origin/batch/15 into fix/narrowed-variant-args

# Conflicts:
#	crates/lin-check/src/checker/expr.rs
- Merge batch/17 into fix/narrowed-variant-args
- Merge commit 'e5eba72d1842a536a0635de384cf9018585e9234' into batch/17
- Merge commit '49db4bde8' into perf/from-entries-fuse
- Merge perf/from-entries-fuse into batch/18
- Merge perf/everyday-lists into batch/18
- Merge commit 'b2eaa3a53b72c2c736015e3710dd1cf002fde01d' into batch/18
- Merge commit 'b50e4d7d1608abbd17bf16cec313f3e2bdc88846' into batch/18
- Merge commit '2c4833469094531facee114cb93b4b9660c88ffb' into batch/18
- Merge commit '6e4c96f02464808f564095d4749831d42b51fde5' into fix/1229-unsolved-params
- Merge commit '24a5e9f5cb4ae8f7a5968059fb508054345bb174' into fix/1229-unsolved-params

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge commit '5227b46c932d10a16a390adf1b3adaf0fb5d1947' into batch/18
- Merge commit 'c52ec85fe' into fix/1208-maps
- Merge commit '3a7415abf7e99d5105628caaf668870ec479331c' into fix/1208-maps
- Merge commit '6e4c96f02' into fix/1208-maps

# Conflicts:
#	crates/lin/tests/integration_topics/narrowing.rs
- Merge commit 'acf01fd924de87b886cc1b689024da525aba5709' into batch/18
- Merge perf/everyday-lists into batch/18
- Merge batch/18 into fix/1224-followups
- Merge commit '04e9a76c4b983f7e9a7c865415fbbc44ab5294ab' into batch/18
- Merge commit '2bc4d4a600cf83445e99a334fddbb1a45acb8d95' into batch/18
- Merge commit 'd3b11ea58c652123632449819ec38e48d06f443f' into batch/18
- Merge commit '49db4bde80c376fccbd875626b18ca53580ba813' into perf/union-read
- Merge commit '6e4c96f02464808f564095d4749831d42b51fde5' into perf/union-read

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
- Merge commit '708b120a3ddea7aaf6a70be59c5fb36de3aa872b' into batch/19

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge commit '213d241632314dc643997f6f0034f93331d48245' into batch/19
- Merge perf/map-reads into batch/19
- Merge commit '9f3a28e710b999b8e443ed6a0c58a440a5cdfd2a' into batch/19
- Merge commit '845466a99f6a977608bf984a2a1868e0df3a0bf2' into batch/19
- Merge commit '14469b96f5363f73fb9a5dbce1cbecdaad1b7381' into batch/19
- Merge commit '8aafaebdf67fc8c56b9b6ca8ee74c1d1cfb119e2' into batch/19
- Merge perf/map-walks into batch/19
- Merge commit 'b83557cde76fb2a86853927695e8095c1d121b6c' into batch/19
- Merge commit '73d76231626f89db9e03ea0e1e629136696e489e' into batch/19
- Merge commit '9edbd578c29a666c10a3130577bfe3765e616168' into batch/20
- Merge commit 'de900ae453ef1aa6da7afca517d37a10de553ed9' into batch/20
- Merge perf/is-null into batch/20
- Merge commit '640d30902' into perf/chunk-sliding-views

# Conflicts:
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	crates/lin-ir/src/lower/combinator.rs
- Merge commit 'dd8f5d75473b61ded23e1851b64e261ba0cae7c9' into batch/20
- Merge commit 'a7fb3b695f992d1903d878e7a4773f16a702658c' into batch/20
- Merge commit '67025d3230894a802fa0992cd720cd00d7b8fb7c' into batch/20
- Merge commit '5ee15c06dc18487d64319baaf84066f03240e678' into batch/20
- Merge commit '5347337d578ff4dc026b0c7b4bf92b1624285f38' into batch/20
- Merge commit '6d68e84efc98e55063b06ef3b653ea4e49211713' into batch/20
- Merge commit '213d24163' into fix/1238-narrowed-member
- Merge commit '16613e15d' into fix/1238-narrowed-member
- Merge commit 'b83557cde76fb2a86853927695e8095c1d121b6c' into fix/1238-narrowed-member
- Merge commit '640d30902e9470f5dc7d5ba5038131b9bf2a2022' into fix/1238-narrowed-member
- Merge fix/1238-narrowed-member into batch/20
- Merge commit '640d30902e9470f5dc7d5ba5038131b9bf2a2022' into perf/everyday-lists
- Merge perf/everyday-lists into batch/20
- Merge commit '9fee8ca1d90d5265ff218797d20837a3924c49b2' into batch/20
- Merge perf/queue-bfs into batch/20
- Merge commit 'e097dd6e8745e4fe5d31513a6f90fd0f7703a2f2' into batch/20
- Merge the AnyVal field read into batch/20
- Merge perf/everyday-lists into batch/20
- Merge commit '9ba13758c3946d84c45d21511a1fbc3858610cb9' into batch/20
- Merge fix/1208-tuple-record into batch/20
- Merge commit 'b00c8eb7e' into perf/everyday-batch21-reads
- Merge the nullable record boxing fix into batch/21
- Merge commit 'a6b10d5343db96f4776e2e55ed9ef0caa24c7de8' into batch/21
- Merge commit 'b1c4981fcd0bf636b0219bd2b4b40b13a3797f6e' into batch/21
- Merge the map-held record copy into batch/21
- Merge commit 'b00c8eb7e9bdc114947b4f0dc66a8ba7a9fb91b2' into perf/everyday-lists
- Merge commit 'caae10111fd93f4095ad39a7120c33285e3ac405' into batch/21
- Merge the wider write refusal into batch/21
- Merge commit 'c8f4fbd89b0d1eeb2a3a47ef931b35937ce0e3f2' into batch/21
- Merge the narrowed field read fixes into batch/21
- Merge commit 'd946ba6c109da5bf6df3bf0b88ef91b004acd04f' into batch/21
- Merge the shared sum node fix into batch/21
- Merge the capture clone fix into batch/21
- Merge commit 'b00c8eb7e' into fix/1258-narrowed-recursive

# Conflicts:
#	crates/lin/tests/integration_topics/narrowing.rs
- Merge the proven generic field read fix into batch/21
- Merge commit 'ba9caa3b160691f4c5a0e18a09ea57c6738e65b1' into fix/1250-generic-write

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge commit '2282e6f45d5fecf2794a797cb0487ddd0bd59c0c' into batch/21
- Merge commit 'e29edfecedd23a145cec1b595ad9e82394465414' into batch/21
- Merge commit '28acee916200bcb3549043b395c0413ab2cc67eb' into batch/21
- Merge the sum variant conversion fix into batch/21
- Merge the literal slot and lost write fixes into batch/21
- Revert "Merge the sum variant conversion fix into batch/21"

This reverts commit e305be7743bc28b42a764471396d0f17656efe4a, reversing
changes made to 7be154fa95c9db5b15ce79405bd015088f8b75a6.
- Revert "Merge the map-held record copy into batch/21"

This reverts commit 56b6042bb5377bef9bb713473d73a7a9d9ad75bb, reversing
changes made to be0ddd3e8f783e61a22722e284258d8d34633a80.
- Merge the sum field box leak fix into batch/21
- Merge commit '0d1ca6c30667adae1668098da040de3496b87b60' into batch/22
- Merge commit 'c000673eb' into perf/matrix-alias-tag
- Merge perf/matrix-alias-tag into batch/22
- Merge commit 'a07726f78c3ffa5802e748a50e0edfd29630fb93' into batch/22
- Merge commit '16d20f972f24ff35c827dd837d3172ef164b3cd9' into batch/22
- Merge commit 'ff109a63c9b4e6e67dd7103683f3989f526d1c13' into batch/22
- Merge commit '354f4791938aab9264e4558605caa7dfda931b9b' into batch/22
- Merge commit '6ed0e7848b778e48755a42b0d72f5cd8dbe22446' into batch/22
- Merge the verifier sum spelling fix into batch/22
- Merge commit '82b76403484a7898118f7c6282c3d0690e59242d' into batch/22
- Merge commit '0ac5048d6c7471c08330345409bd7f67964eb76b' into batch/22
- Merge commit '65907a6c1f560c142a810bac4d0ce5bddc5eb822' into fix/1263-recursive-name-shape
- Merge commit 'd943ed646' into fix/1266-box

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge the recursive name shape fixes into batch/22
- Merge perf/match-fields into batch/22
- Merge commit 'dd40a21dcf70df2094c85ebd5b717010637d49cb' into batch/22
- Merge commit 'cd6f3482e946c4ad3b64b2555dcf6553cf43ffef' into batch/22
- Merge the sub-union binding fix into batch/22
- Merge commit '6c693426b99e1c0e6119d697842eb055d891fdd4' into batch/22
- Merge commit 'cb851fd655daf4d26ccee1f69ef436200e617375' into batch/22
- Merge commit '354f4791938aab9264e4558605caa7dfda931b9b' into fix/fn-value-defaults

# Conflicts:
#	crates/lin-ir/src/lower/call.rs
- Merge commit 'aed23797328360aba6e92a7c01f0c90ff014ce38' into fix/fn-value-defaults

# Conflicts:
#	crates/lin/tests/integration_topics/narrowing.rs
- Merge commit '01fb8b0ee7677c36906738bd25def34411675262' into batch/22
- Merge commit 'ea5361afa12d883db97fff5568b9db2cc5ba2011' into batch/22
- Merge perf/slice-in-place into batch/22
- Merge commit 'c0f3fc0dee811e6f9d8248d65e7edbf9a238e784' into batch/22
- Merge commit 'ea5361afa12d883db97fff5568b9db2cc5ba2011' into fix/1271

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit 'ffde7d9c58bb28b7bb57746ce4c041744af73bc1' into batch/22
- Merge commit 'b1e118dd2b71542864e4f2cca5447bf8021c7966' into HEAD
- Merge commit 'cd6f3482e' into perf/matrix-alias-tag
- Merge commit '046a3e2f3d30a8390718b3f51fe2b8661f86343c' into HEAD
- Merge fix/1208-tuple-record into batch/23
- Merge commit '3fdb665d9cb67f84222d09cf5ffcf314a01099f9' into batch/23
- Merge fix/batch23-exhaustive into batch/23
- Merge fix/1293-recursive-compare into batch/23
- Merge perf/borrowed-chain into batch/23
- Merge fix/1298-tuple-list-copy into batch/23
- Merge commit '8ce7b38bec0c8816d8f37888b3f3cf78b1b13213' into batch/23
- Merge commit '5b2519857d49031db915eea4434c8944547fc5b8' into fix/same-spelled-out

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge fix/same-spelled-out into batch/23
- Merge commit 'd84fa67c5' into fix/1253-sum-field-on-23

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge fix/1307-recursive-shape into batch/23
- Merge fix/1253-sum-field-on-23 into batch/23-without-1252
- Merge commit 'ec90875f4' into fix/1303-wide-union

# Conflicts:
#	crates/lin/tests/integration_topics/lost_writes.rs
- Merge commit '9549f583e93ce128ea0a695d85efa0b99ce35314' into perf/1252-reexpansion
- Merge commit '6c693426b99e1c0e6119d697842eb055d891fdd4' into perf/1252-reexpansion
- Merge commit '7314ee021' into fix/1252-1272
- Merge origin/batch/23 into fix/1252-1272
- Merge commit '7ad61a8aaf481dcf5bfbc44bc589f352eccdb2a1' into batch/23
- Merge fix/1253-sum-field-on-23 into batch/23
- Merge commit '69f6bf87deb0a07f1e8546704b192f0ef041cb76' into batch/23
- Merge commit 'e2bce0108665d23283ea18665d4811d0ad74f10a' into batch/23
- Merge commit '9f0bbdbaa4fd14c58adfda8921465f7ebbce98a4' into fix/1290-literal-writes
- Merge commit 'cc8e944421a255584aa5b683461c59b75a15b861' into batch/23
- Merge fix/batch23-1308 into batch/23
- Merge commit 'de08396e8956b8af6645e1a4220149a2be2f094a' into HEAD
- Merge fix/1255-one-commit into batch/23
- Merge fix/batch23-1305 into batch/23
- Merge fix/recursive-store into batch/23
- Merge commit '95d21b9bf2725b94c53db88f15b2a6619387efb3' into HEAD
- Merge commit 'f5c33c74ca7d7b1bd43df00af8fadfdbe4c33ae1' into batch/23
- Merge the batch without the one-spelling group, keeping the group with its representation rule
- Merge commit '2b88dd6acb43f6804fa7bb3e4e39aef650daa55b' into batch/24
- Merge fix/1300 into batch/24
- Merge commit 'de05923f4' into batch/24
- Merge commit '2f5f2e8a8' into batch/24
- Merge commit 'a376c11f5' into batch/24
- Merge commit '33ad50b1e' into perf/borrowed-chain-last

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge commit '142661034' into batch/24
- Merge fix/1311 into batch/24
- Merge commit '257ac2d89' into batch/24
- Merge commit 'de08396e8' into fix/1320-union-order
- Merge fix/1320 into batch/24
- Merge fix/1306 into batch/24
- Merge perf/window-storage into batch/24
- Merge commit 'de05923f4' into fix/1298-argument-rule

# Conflicts:
#	crates/lin/tests/integration_topics/arrays.rs
- Merge commit 'ec90875f4' into fix/1298-argument-rule

# Conflicts:
#	crates/lin-check/src/checker/expr.rs
#	crates/lin-ir/src/lower/coerce.rs
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge fix/1298 arguments into batch/24
- Merge perf/borrowed-chains into batch/24
- Merge commit '935c43175' into fix/1303-stage2

# Conflicts:
#	crates/lin/tests/integration_topics/lost_writes.rs
- Take the storage rule for recursive unions out again
- Merge commit '58fc7f12a523c3a3d9a93036416a3e1be8a2df27' into fix/1303-stage2
- Merge fix/1303 stage 1 into batch/25
- Merge commit '58fc7f12a523c3a3d9a93036416a3e1be8a2df27' into batch/25
- Merge commit '256a7fdccbef0de70a0563daa9a99ddf180919e8' into batch/25
- Merge batch 24 into perf/stack-list-ops
- Merge commit '6c98cbc1c38276ac9f760c0a1ff7998b5b4373a7' into batch/25
- Merge commit '2b88dd6acb43f6804fa7bb3e4e39aef650daa55b' into fix/1326
- Merge commit '935c43175' into fix/1326
- Merge fix/1326 into batch/25
- Merge commit '935c43175' into perf/borrowed-record-elem

# Conflicts:
#	crates/lin-ir/src/lower/packed_source.rs
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/records.rs
#	docs/PERFORMANCE.md
- Merge commit '501f8129c01b7946fe6c32e6042209b46913b4e5' into perf/borrowed-record-elem
- Merge commit '0b867989dcd283cbe0349c60c7169beaa3fb3655' into batch/25
- Merge commit 'ef0de5ee6a714d7ce0dfeaea9f65538328e380ec' into batch/25
- Merge batch/24 into fix/1313-on-23
- Merge batch/25 into fix/1313-on-23
- Merge commit '6c8e26ea040d81e3b6472b00087be846500574e3' into batch/25
- Pop, removeAt, insertAt
- Merge perf/stack-list-ops into feat/list-remove-insert
- Merge batch/25 into feat/list-remove-insert
- Merge batch/25 into feat/list-remove-insert
- Merge commit '2dc4f511f' into batch/25
- Merge batch/25 into fix/1235-fault-untraced
- Merge fix/1235-fault-untraced into batch/25
- Merge commit 'c558598deb16f5077812062322f26024aca30fd8' into batch/25
- Merge commit 'aa4154cd4537e37a0232f15b1161754748a24df7' into perf/borrowed-chain-call
- Merge commit '74f522c44' into batch/26
- Merge commit 'bc017e03d70aa3e239638f80debb0969b331bcf6' into fix/1330-holders
- Merge commit '79975e5f1' into fix/1330-holders
- Merge commit '95c515224f9dcea711595103728a737a72ee1337' into batch/26
- Merge commit '2b88dd6acb43f6804fa7bb3e4e39aef650daa55b' into fix/1265-narrow-hint
- Merge commit '501f8129c01b7946fe6c32e6042209b46913b4e5' into fix/1265-narrow-hint
- Merge batch/25 (bc017e03d) into fix/1265-narrow-hint
- Merge commit 'aa4154cd4537e37a0232f15b1161754748a24df7' into fix/1265-narrow-hint
- Merge fix/1265-narrow-hint into batch/26
- Merge commit 'bc017e03d70aa3e239638f80debb0969b331bcf6' into fix/1328-frozen-fnval
- Merge commit 'aa4154cd4537e37a0232f15b1161754748a24df7' into fix/1328-frozen-fnval
- Merge commit 'f522e09747c08b07443c144213bc4f05f3550029' into batch/26
- Merge commit '313f9e3daacfa0d4396b1eca68799c737deb4223' into batch/26
- Merge master into perf/removal-bounds-elide
- Merge commit 'a2c906ccc8e7e9f48aada872d1706ce29c1edf27' into batch/26
- Merge fix/1329-phi-narrowed-capture into batch/26
- Merge fix/1326-other-variant into batch/26
- Merge commit 'aa4154cd4537e37a0232f15b1161754748a24df7' into fix/1336

# Conflicts:
#	crates/lin/tests/integration_topics/lost_writes.rs
- Merge commit '6c8f2739467f3d829c1bc03d5f7c96dda8548378' into batch/26
- Merge commit 'ac095658cdcbc0eb24af10050d9c1c68a8d5fabc' into batch/26
- Merge commit '3b9c82ccfdf6b6c32797e5b2e8d5809934bb4b10' into batch/26
- Merge commit 'b9ffcf1c0c7113177074800a8e0d63f30933d992' into batch/26
- Merge commit '808a40552d6c62661ce896f5fb744e57cf03f773' into batch/26
- Merge fix/conform-cycle into batch/26
- Merge commit 'bc017e03d' into fix/1322-literal-slot
- Merge fix/1322-literal-slot into batch/26
- Merge commit 'bc8c9a47d0fe46737820f73e230ae8dc0916910c' into fix/1330-storage

# Conflicts:
#	crates/lin/tests/integration_topics/lost_writes.rs
#	crates/lin/tests/integration_topics/sums.rs
- Merge fix/1322-tuple-slot into batch/26
- In-place list edits in the lists comparison (pop, removeAt, insertAt)
- Merge bench/list-ends into batch/27
- Merge perf/nested-counts into batch/27
- Merge fix/1290-literal-union-writes into batch/27

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge fix/1352-null-receiver into batch/27

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge fix/trailing-operator into batch/27

# Conflicts:
#	crates/lin/tests/integration_topics/checker.rs
- Merge fix/1316-test-guard-pads into batch/27
- Merge fix/literal-key-miss into batch/27

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge fix/1311-shared-conversion into batch/27

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge master into batch/27
- Merge fix/batch27 into batch/27
- Merge commit '45729fdb4c025524de6943994c4856eb4b725852' into fix/1330-storage
- Merge fix/1330-storage into batch/28
- Merge commit 'a2672afe3539ecf002ff013afd8453ef60342d7d' into fix/1323
- Merge commit '45729fdb4c025524de6943994c4856eb4b725852' into fix/1323
- Merge commit '472f5bbdc59bda8e42b4aed8e04d88eac14a3f46' into fix/1323
- Merge fix/1357 into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/lost_writes.rs
- Merge perf/borrowed-map-read into batch/28
- Merge perf/raptor-load into batch/28
- Merge commit '45729fdb4c025524de6943994c4856eb4b725852' into perf/list-edits
- Merge perf/list-edits into batch/28

# Conflicts:
#	docs/PERFORMANCE.md
- Merge perf/string-reads into batch/28
- Merge perf/append-inline into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/strings.rs
- Merge 538fa67d7 into batch/28
- Merge perf/entries-tojson into batch/28

# Conflicts:
#	crates/lin-ir/src/rc_insert.rs
#	crates/lin-runtime/src/string.rs
#	crates/lin/tests/integration_topics/maps.rs
#	crates/lin/tests/integration_topics/records.rs
- Merge batch/27 into fix/1311-shared-conversion; forget a faulting store's copies as it unwinds
- Merge fix/1311-shared-conversion into batch/27
- Merge master into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge perf/eq-sort into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/arrays.rs
#	crates/lin/tests/integration_topics/rc_leaks.rs
#	crates/lin/tests/integration_topics/strings.rs
#	docs/PERFORMANCE.md
- Merge commit 'c00fadc278ec7e604866dcca6743510dbf82aec9' into perf/raptor-load
- Merge perf/raptor-load into batch/28
- Merge origin/master into fix/1361-chain-write
- Merge fix/1311-shared-conversion into fix/1361-chain-write
- Merge fix/1361-chain-write into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge origin/master into fix/string-list-stamp
- Merge fix/string-list-stamp into batch/28
- Merge fix/args-musl into batch/28

# Conflicts:
#	benchmarks/ir-snapshots/compare__csvparse__csvparse.txt
#	benchmarks/ir-snapshots/compare__lists__lists.txt
#	benchmarks/ir-snapshots/micro_generic_combinators.txt
#	benchmarks/ir-snapshots/micro_map_entries.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_string_index.txt
#	crates/lin/tests/integration_topics/misc.rs
- Merge fix/export-imported-name into batch/28
- Merge commit 'aa4154cd4537e37a0232f15b1161754748a24df7' into fix/1266-1314
- Merge commit '67b9183a3a03ac1cadaaa54bce53c4c859991f6a' into fix/1266-1314

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
#	crates/lin/tests/integration_topics/sums.rs
- Merge commit '45729fdb4c025524de6943994c4856eb4b725852' into fix/1266-1314
- Merge commit '40a5dff3b1746c2376b97a758a4be109aadccad3' into fix/1266-1314
- Merge fix/1266-1314 into batch/28

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge fix/export-imported-name into batch/28
- Merge fix/frozen-nested into batch/28
- Merge commit '495ac5c1282ce48a034dc5733f478570b4d5a563' into fix/reduce-seed-ownership
- Merge fix/reduce-seed-ownership into release/2.1.0-fixes
- Merge fix/union-copy-warning into release/2.1.0-fixes
- Merge fix/factory-crash into release/2.1.0-fixes
- Merge perf/long-record-function into release/2.1.0-fixes
- Merge fix/json-write-ring into release/2.1.0-fixes
- Merge fix/stack-join-release into release/2.1.0-fixes
- Merge fix/json-write-ring into release/2.1.0-fixes

### Performance

- **runtime**: Radix sort integer sortBy keys
- **codegen**: Cap the SLP vectoriser at 128 bits
- **ir**: Read record element fields in place instead of retaining the element
- **stdlib**: Drop groupBy's per-row map retain and discarded result boxes
- Vectorise position-of-minimum/maximum loops over integer arrays
- Leave short scans on the loop and keep the search out of line
- Unroll the minimum pass of the position search
- Count range(a, b) sources of map, filter, some, every and find instead of building them
- Store a scalar map result straight into its preallocated array
- Give the range combinator benchmark enough work to measure
- Read number lists directly in combinators
- Run the remaining list combinators as direct loops
- Fuse map read-then-write inside functions
- Append to a uniquely owned string in place
- Follow string appends through joins and tail calls
- Skip appends that cannot happen; tests, micro benchmark and docs
- Append only to variables and accumulators; snapshot the append benchmark
- Find the fields of a large parsed object through a hashed index
- Keep the small-record field search inline
- Pad strings in one allocation
- Sort with loops so elements are read unboxed
- Append in place to map entries and nullable string variables
- Append to strings held in a top-level record or map
- Add padding and string sort micro benchmarks and catalogue rows
- Look a record up once when a map entry is read twice
- Check a chain over a value that may be a stream in linear time
- Decode JSON files straight into typed records, match strings without a box, keep compiled patterns
- Carry record and array reduce accumulators unboxed and count range sources
- Walk zip's two lists directly when map, reduce or for consume the pairs
- Sort records under a literal comparator by position
- Unroll small constant-trip range loop nests
- Keep range loops that build values looped
- Document the list-pattern techniques
- Specialise functions for capturing lambdas and unroll small self recursion
- Keep destination-passing entries and lifted lambdas intact under specialisation
- Copy list ranges and reversals in bulk, read tagged elements inline, fold sum/product into their chain
- Extend a spread literal's dying accumulator in place
- Extend append, concat and map-entry lists in place too
- Keep the element kind when a number list is appended to a mixed one
- Compare a packed array's descriptor inline before asking whether it holds the target
- **time**: Write and read dates without temporary allocations
- **stream**: Take lines and blocks from a buffer by cursor, not by draining its front
- **datetime**: Read canonical ISO text in place in parseIso
- Cap the compiled size the pattern caches keep
- Order only what is read after sortBy
- Make indexing and length of non-ASCII strings cheap, and format integers in place
- Leave the inline string length to the string search change
- Keep the short and ASCII string paths out of the cursor's stack frame
- Keep the substring cursor path out of line
- Merge positions for any sort comparator
- Write CSV into one buffer
- Prefetch records ahead in record-list walks
- Record branch-free filtering as a measured negative
- Prefetch only in walks of long record lists that hold one list
- Correct the branch-free filter measurements
- Compile toString of a number, boolean or string like its interpolation
- Fuse map/filter stages into a reduce with any accumulator
- End a fused chain in length, min, max, some, every, find and while
- Feed a written-out flatMap list to the next step without building it
- Leave min and max unfused; record the fold and flatMap results
- Keep float folds out of loops that skip elements
- Skip walking a list stamped as holding only strings
- Serialise JSON without intermediates
- Keep a record packed in a union with Error
- Keep a record packed in a union with Error
- Copy a record that could pass is Error into a union with Error
- Decode maps, sum types and unions in one pass
- Splice a literal filter predicate over record lists and lists holding them
- Keep a find's tag test from reaching later loops over the same number list
- Test a number list a block at a time in some, every and find
- Reuse one window when map only reads what sliding or chunk hands it
- Read a record by a computed key without building a map of it
- Build concat and reverse of take, drop and slice as one list
- Share one string searcher and size join in two passes
- Compare two dates by their fields
- Append one string to another without measuring interpolation parts
- Search a number list a block at a time in indexOf
- Read a map entry's scalar or string key and value without boxing them
- Take no reference to a list element a string test only reads
- Compare two string sort keys without ranking their kinds
- Wake race, parallel and timeout when a promise settles instead of polling
- Run async thunks on reused threads
- Block every signal on a parked thread, and give a reused one its caller's mask
- Cheaper lines and callbacks on lazy streams
- Sort a String list by position in the compiler, and compare two strings once
- Update the IR snapshot for the compiler's string sort
- Scan short strings in place for one-byte needles too
- Compare characters without building strings, step non-ASCII text, borrow regex subjects
- Update the micro_string_index IR snapshot
- Rewrite a chain over zip to one over the positions of its lists
- Fuse every chain over zip, and zipWith, without building pairs
- Keep tail calls and argument order when rewriting a chain over zip
- Build a regex Match with one pass over its fields and one copy of the matched text
- Test string prefixes and suffixes in line
- Inline the cursor step of non-ASCII string indexing
- Fuse a record filter into a chain
- Read record lists directly in a chain over zip
- Decide object patterns on a sum by its tag
- Compare integer, Boolean and String sort keys in place
- Answer unequal strings before calling the string compare
- Walk entries(m) without pairs, and sort by a difference comparator as a key sort
- Build the record a spread of records writes
- Convert a spread-built record as a whole where a field needs it
- Convert a spread-built record as a whole where a field needs it
- Find over records reads in place, and flatMap over part of a list builds no list
- Keep the long-string searchers out of the short one-byte search
- Store map(..).fromEntries() entries from the callback, without building pairs
- Inline a lambda applied where it is written, typing its parameters from the arguments
- Compare a union with a scalar or string member without boxing it
- FindIndex and findLastIndex with a literal predicate walk in the caller
- Benchmark and snapshot the map-building and search loops
- Benchmark and snapshot the map-building and search loops
- Type an applied lambda's arguments once
- Unique hashes and compares values instead of building a key string for each
- MinBy and maxBy over records read each record in place
- A take, drop or slice that is only read is a view of its source
- Join reads a slice view; test views of sources that change, are captured or die
- Update the lists IR snapshot after merging batch 17
- Skip a typed record's fields when a map's values cannot hold a container (#1208)
- Narrow a tested value in place when nothing needs copying (#1208)
- Read a union list element into stack storage when its box does not escape
- Read a record element of a union list into stack storage too
- Return a stack-read list element in registers
- Release a stack-read element only when it holds a payload
- Loops over a map's union values read the map as they go, without a list or a box per value
- Tuple elements of a union type are read into stack storage
- A once-only initialiser storing what it defines is not a reassignment
- Keys() and string values() loops walk the map, and at() is a plain read
- A typed closure entry for any signature a direct call can pass, not only scalars, strings and packed records
- A type test on a nullable record or sum no longer boxes it
- Walk the source for a step over chunk or sliding
- An integer literal type is passed to the typed closure entry as its storage type
- Read a union field of a record in a list from its slot instead of copying the record
- Store into a Boolean[] inline
- Emit number casts as instructions
- Fill a tagged list in one runtime pass
- Stop recomputing the sealed-record and sum-type predicates on recursive types
- A default for a field of a possibly absent record branches on the record
- A slot of a tagged list is known not to be null
- A value boxed into a join stays on the stack
- A list read from a field, list or map holds no reference across a write into itself
- Look a string key up without a second call
- Read a character of an ASCII string inline
- Replace in a string without copying it twice when nothing matches
- Walk a map's values without a list whatever their type
- Sort text keys by their bytes, not through the tagged comparator
- Is one variant of a sum that may be null reads the tag off the node
- An element read takes no reference while nothing can write its list
- Read a row's pointer from a list of lists once outside the loop that writes its elements
- The map statistics check is inline
- A number cast does not end a borrowed read
- Read and write canonical ISO 8601 times without the general parser
- Trim ASCII whitespace by byte
- Remove imported functions nothing reaches before the IR passes and code generation
- Cheaper whole-type keys for the sum-discriminant memo and the immutability analysis
- Compare literal fields of a typed record where they are, without boxing it
- Stop copying the type environment and function bodies to read them
- Compare literal fields of a typed record where they are, without boxing it
- Cut a list in place with take, drop and slice when nothing else can see it
- Keep the element release of a dropped list inline
- Record a compared descriptor pair only when there is a nested one to follow
- Remember the last descriptor pair that compared equal
- Borrow the records a chain of field reads passes through
- Take records whose union fields differ only in spelling for one layout
- Take records whose union fields differ only in spelling for one layout
- **runtime**: Short paths for a push with room and for a pop
- Borrow the last value of a chain of field reads when nothing keeps it
- Replace in a short string without setting up a searcher
- Test a number list once for a step over its windows
- Keep a chain's value borrowed while only reads and scalar writes follow it
- Only views stay unpinned across a scalar store
- **runtime**: Cut elements from the front of a list without moving the rest
- **runtime**: Keep a list's front count in the upper half of its stride word
- Test a number list once for a step over its windows
- Borrow each record in a step over a record list that writes no list
- Mark borrowed records on their list, so every ownership pass sees the read; leave field-only callbacks to the in-place read
- Continue a deep walk when the stack runs low, without counting levels
- Keep devirtualising callbacks that only read a narrower record
- A callback that only reads its converted record needs no mark
- Keep a chain read borrowed past calls and reads that release nothing
- Bound release depth by the stack address, not a counter
- Do not build an unread result, and move an element read then removed out of its list
- Store a number of the shape's own type without checking it
- Write through a nullable map variable without copying its box
- Borrow the value read through a nullable map
- Take the map before the key in a read through a nullable map
- Parse streamed CSV records in place
- Specialise private generic helpers of stdlib modules (#1359)
- Shift scalar slots, not bytes, when inserting into a list (#1359)
- **runtime**: Search short texts without building a memmem searcher
- **ir**: Test a string once for a range loop that reads it by index
- Append to a string in generated code when it has room
- Guard no walk of a container that holds none
- Walk a map's entries reading only the parts used, and do so for entries(m, f)
- Borrow the strings a map walk reads
- Write toJson fields from their slots and quote short strings in one pass
- A store that converts nothing pays only a test for the shared-copy table (#1311)
- Guard the record field store without a closure
- Branch on each answer of an inline string comparison
- Copy a scalar sort's input in bulk
- Fill a dropped CSV row map again for the next row
- Pack a recursive record with an optional list or map field
- **ir**: Gather a function's alias facts once when eliding RC

### Refactor

- One coerce for a nullable sum receiver's node
## [2.0.3](https://github.com/Lin-Language/Lin/compare/v2.0.2...v2.0.3) - 2026-12-21

### What can break when upgrading from 2.0.2

2.0.3 is the first public 2.x release and the first with `return`. Most programs build unchanged; these are the cases that need an edit.

- **`return` in multi-statement bodies.** A function body that is a single expression still returns it implicitly. A body with more than one statement now needs `return` for its result.
- **Null checks don't survive everything.** A check like `if x != null` no longer narrows `x` after anything that might undo it (an assignment, or a call that can write to it), or inside a loop body or function literal. Check again where the compiler asks.
- **Looser list types need a copy.** A list can't be used as two different element types at once. Write `[...names]` to make a copy with the other type.
- **Records passed to functions with inline record parameters are the caller's record.** Writes inside the function now reach the caller's record, where 2.0.2 sometimes changed a copy.
- **Writes that would be lost are compile errors.** Passing a record to a parameter of a narrower named type, or a variant to a sum-typed parameter, makes a copy. If the function writes to that copy, the call is now refused, with a message saying how to keep the write. Writing to a returned copy is refused the same way. Explicit copies such as `val v: Named = user`, and storing a record in a declared `Named[]`, are still allowed.
- **A few other programs 2.0.2 accepted are now refused** because they lost a write silently: storing a wider record into another parameter's list or map, writes through a list returned under a declared list type, and similar cases. Each error explains the copy and the fix.

Known limits: a call through a function held in a variable is not checked for lost writes (spec §13).


### Bug Fixes

- **codegen**: Release the owned box when a union-receiver field read projects into a sum node
- **ir**: Keep a var assigned as a branch tail, merge && / || RHS rebinds, support local mutual recursion; fix(check): invalidate stale var narrowing in all enclosing scopes
- **ir**: Lambda-lift local mutual recursion; fix(ir): stop sinking vals whose call may have effects; fix(check): closure-assigned vars are not narrowed in closures, int-literal types are numbers; fix(lex): keep line breaks before synthetic tokens; fix(codegen): capture descriptor symbol names
- **ir**: Place local function groups after the bindings they capture; fix(check): literal unions outside Int32 are not operands; remove narrowing changes
- **check**: Var narrowing as a flow analysis
- **check**: Closures that escape a finished callback stay reachable; per-function non-retaining callee list
- Keep an empty array branch joined with a non-array type; near-linear postdom and liveness; large compiler stack
- Canonicalise the executable directory so it matches sourceDir on every platform
- Fix merge
- Materialise empty arrays in the joined type through objects, spreads and calls
- Named function with anonymous record params as a combinator callback
- By-name callbacks with anonymous record params act on the caller's record
- Drop the compile error for stored anonymous-record-parameter functions
- A static array literal stored under several globals is one aliased array, keep it on the heap
- Return in unit functions, formatter keeps meaning and comments, migrate fixtures
- **check**: Early returns are equivalent to tail values in narrowing, typing, widening, lowering and the formatter
- **check**: Literal-pattern arms, dynamic literal retag, returns in initialisers, stream affinity, thunk globals, parser branch column
- Return in non-block lambda bodies, index facts after survivors, match stream flow, migrate-return atomicity
- Unreachable fallthrough of an all-paths-return inline lambda body no longer feeds the exit phi
- Store integer-literal types with a member outside Int32 as Int64
- Keep bare narrow literal types in records, parse negative wide literal patterns
- Reject a wide literal type where an integer it does not fit is expected, keep containers invariant across storage widths, reject integer literal types beyond Int64
- Print i64::MIN as an Int64 however it is lexed, reject a negated literal below it
- Reject or copy unsafe sharing of a caller's record with an inline record parameter, and keep a spread from retyping earlier fields
- A spread cannot retype fields written before it; tests and docs for inline record parameter sharing
- A record literal assigned into a sum array is built as the sum's node; tests for the fault fixture and the shared node
- A spread of a dynamic value types earlier fields AnyVal instead of being an error
- A library mutator writes through only its mutated argument; two different views joined are opaque; explain a dynamic-spread type mismatch
- Assigning a slot of a literal built in the function is not a write through a parameter
- Storing an inline record parameter in a map or array is not a write through it
- A nested record or record array read at a different type no longer leaks the converted value
- A looser view of an array or map is refused unless the callee only reads it
- View analysis follows match, rest destructuring and var; library functions that keep an argument are not read-only
- Classify library functions by module and name from one shared table; unlisted functions may write; clearer message when a callee cannot be seen
- A narrowed read of a nullable numeric array element reads the stored value
- A module var read by a closure in a narrowed branch keeps its initial value
- An index fact no longer outlives a write through another name or a function literal boundary
- A structural is on a map, a sum field and a nested nullable field no longer crash; nested and null writes reach the stored value
- **check**: A sum-typed scrutinee keeps the tag-based narrowing
- **check**: Only a same-record test's facts survive a read-only call
- **rc**: A store into a container counts as a clobber of a borrowed read of it; test-origin facts survive read-only calls
- **ir**: Release the sum nodes a frame holds when a fault unwinds through it
- **codegen**: Release the arguments a closure wrapper projected when its body faults
- **codegen**: Release a tail-call slot's owned value when its function faults
- **ir**: A value held only for a later merge is released when its function faults
- **codegen**: Free the argument boxes of an indirect closure call when the callee faults
- **ir**: Release the value of an element store that faults on an out-of-range index
- **codegen**: Do not let LLVM assume a closure release leaves its captures alone

### Documentation

- Say which record fields toString prints
- Correct the struct-of-arrays snippet and claims
- Record measured flat-array header hoisting results
- Refresh the struct-of-arrays numbers against host-tuned Rust
- Scan-loop hoist and partial unroll in the performance catalogue
- Keep the length-load comment with its load
- Docs and tests for the single-expression body rule; warn on discarded call results
- Early returns and the flow analysis
- Drop return from single-expression examples, describe return in the Lin guide
- Catalogue sum-array stores, immortal variants and in-place parsing; update IR snapshots
- PR number in the sum-array catalogue rows
- **bench**: Do not attribute C# gaps from a generic-target NativeAOT build
- Docs, LSP: ADR-050, spec 5.9.1; hidden parameter never shown in editor output
- Looser array and map views in the specification; unit tests
- Narrowing is dropped by possibly aliasing writes and function literals
- Same-record narrowing (spec 13, 19.1, ADR-015)
- Colour return in the docs site's code examples
- Per-call judgement of stores into inline record parameters
- Per-parameter decision, joins of locals, record returns and stored parameters for inline record parameters
- Joins of declared record returns, literal arguments and records holding the parameter
- Restore the ADR-050 limits bullets after the merge

### Features

- Return statements (Node.js-style; implicit only for one-line bodies)
- Implicit return for any single-expression body that is not an indented block
- Make return a checked, lowered statement instead of an AST rewrite
- Forgotten-return warning, migrate-return fixes, tests and docs
- **check**: A structural is on one matching record member keeps the value as that record
- **check**: Read and write a same-record binding through its stored value
- **check**: A write through a record narrowing of a boxed value reaches the stored value
- **check**: A call to a read-only library function keeps the facts
- **check**: A structural is on a hidden record parameter plans from its declared record

### Other

- Merge pull request #998 from Lin-Language/fix/if-is-narrow-leak

fix(codegen): release the owned box when a union-receiver field read projects into a sum node
- Merge pull request #1001 from Lin-Language/docs/record-extra-fields

docs: say which record fields toString prints
- Particle layout study (records vs struct of arrays) with Rust references
- Merge origin/master
- Merge pull request #1000 from Lin-Language/fix/branch-tail-assign

fix(ir): lost branch-tail assignments, dropped effectful calls, local mutual recursion
- Merge remote-tracking branch 'origin/master' into bench/particle-layout
- Merge pull request #1003 from Lin-Language/bench/particle-layout

bench: particle layout study and struct-of-arrays guidance
- Merge origin/master into perf/scalar-array-tbaa
- Var narrowing as a flow analysis
- Adopt joined array type for empty array branches
- Merge origin/master
- Merge pull request #1002 from Lin-Language/fix/anyval-empty-array-and-postdom

fix: AnyVal empty-array joins, near-linear compile time in long functions, deep nesting, executableDir
- Merge origin/master
- Merge pull request #1005 from Lin-Language/fix/var-narrowing

fix(check): var narrowing as a flow analysis
- Merge origin/master into perf/scalar-array-tbaa
- Merge pull request #1006 from Lin-Language/perf/scalar-array-tbaa

perf(codegen): vectorise loops over every flat scalar array type
- **dijkstra**: Declare the graph as Edge[][]; fix(fmt): keep the parentheses of an argument lambda with a return type
- Merge pull request #1007 from Lin-Language/bench/dijkstra-types

fix(fmt): keep parentheses on typed argument lambdas; type the dijkstra benchmark graph
- Merge bench/dijkstra-types
- Merge pull request #1008 from Lin-Language/perf/scan-loop

perf: hoist flat-array data pointer and partially unroll scan loops
- Merge pull request #1009 from Lin-Language/fix/reduce-unannotated-reducer

fix: by-name callbacks with anonymous record params (segfaults and lost writes)
- Build the Rust comparison programs for the host CPU
- Merge pull request #1012 from Lin-Language/bench/native-rust

bench: build the Rust comparison programs for the host CPU
- Merge origin/master into feat/return-statement
- Merge remote-tracking branch 'origin/master' into feat/return-statement
- Check early returns flow to the declared return type in the mono verifier
- A single-expression function body returns its value however it is laid out; redo the migration from master
- Merge master: flow-based narrowing, local function groups; migrate new .lin and test programs
- Materialise empty arrays in every returned value; tests for early returns with flow narrowing, local function groups, short-circuit reassignment and val sinking
- Keep a narrowing after a diverging branch unless the surviving branch widened it; generator cases for early returns with flow analysis
- Merge remote-tracking branch 'origin/master' into feat/return-statement
- Merge remote-tracking branch 'origin/master' into feat/return-statement
- Merge pull request #995 from Lin-Language/feat/return-statement

feat!: return statements (single-expression bodies return implicitly)
- Merge origin/master into fix/static-array-alias
- Merge pull request #1013 from Lin-Language/fix/static-array-alias

fix: keep an array aliased by another global on the heap instead of static storage
- Merge remote-tracking branch 'origin/master' into fix/literal-union-width
- Merge fix/static-array-alias into fix/literal-union-width
- Merge origin/master into fix/literal-union-width
- Merge origin/master into fix/literal-union-width
- Merge pull request #1011 from Lin-Language/fix/literal-union-width

fix: store integer-literal unions with a member outside Int32 as Int64
- Inline record parameter safety analysis refinements
- Merge remote-tracking branch 'origin/master' into perf/sum-arrays
- Interp uses a tagged-union token type like the Rust enum
- Merge remote-tracking branch 'origin/master' into perf/sum-arrays
- Merge pull request #1015 from Lin-Language/perf/sum-arrays

perf: arrays of sum types without boxes, generated drops, immortal variants, in-place substring parsing
- Merge remote-tracking branch 'origin/master' into fix/inline-record-safety
- Merge origin/master into bench/java-csharp-nim
- Merge pull request #1019 from Lin-Language/bench/java-csharp-nim

test(bench): add Java, C# and Nim to the cross-language comparison
- Merge remote-tracking branch 'origin/master' into fix/inline-record-safety
- Hidden record-bounded type parameter for inline record parameters, bounds persisted in the module cache
- Judge sharing of hidden record parameters at instantiation
- Unions for joins, spread, overload ranking, value forms
- Bound check at call sites, declared view in patterns
- Nested sealing, annotated local, errors for joins, tests updated
- Join error at instantiation, tests adjusted
- Merge pull request #1020 from Lin-Language/fix/inline-record-safety

Fix memory-safety holes when a caller's record is shared with an inline record parameter
- Merge origin/master into feat/inline-record-generics
- Whole-parameter flows at the hidden type share, unions of records are written in place, alias parameters get the hidden parameter
- Annotated local takes exactly the declared fields; docs and tests
- Delete the per-layout specialisation: every inline record parameter, alias instances included, takes the hidden parameter; docs
- A write into a wider nested record of an inline parameter reaches the caller's record
- A join of an inline parameter with a fresh record that is only read is typed at the declared record
- A read-only join pushes each read into its branches so the source is read live; tests for writes to the source
- Merge pull request #1027 from Lin-Language/fix/array-element-writes

fix: a looser view of an array or map can only be taken by a function that does not write it
- Merge origin/master into feat/inline-record-generics; hidden parameters converted to the declared record are judged for looser array and map views
- Hidden parameters: accept looser container views as master does, refuse returning or storing one
- Merge origin/master into fix/nullable-reads
- Merge pull request #1032 from Lin-Language/fix/nullable-reads

fix: nullable array element reads after a null check, and module vars captured in narrowed branches
- Merge remote-tracking branch 'origin/master' into feat/inline-record-generics
- Index narrowing sees through an inline record parameter
- Merge origin/master into fix/stale-narrowing
- Merge remote-tracking branch 'origin/master' into fix/stale-narrowing
- Merge pull request #1033 from Lin-Language/fix/stale-narrowing

fix: an index fact no longer outlives a write through another name or a function literal boundary
- Merge remote-tracking branch 'origin/master' into feat/inline-record-generics
- Check record literal arguments and defaults against an inline record parameter's declared fields
- Merge pull request #1026 from Lin-Language/feat/inline-record-generics

An inline record parameter keeps the caller's record type
- Carry the element type of an array or map of inline records as a hidden parameter; refuse a write that would reach a copy of an element

An inline record parameter that is the element of an array or map, at any depth, is bounded by the declared fields
like a single inline record parameter, so the function reads and writes the caller's own records and a returned
element keeps the caller's type. A looser array of inline records in a union or field is given a copy of each
differing element, and a write through it, including from a callback, is a compile error.

Fixes #1035
- A record literal checked against a union of records is built as the member it matches, so the join shares the other record

A branch literal directed at a union of records was typed as an unsealed record, which made the union a map-backed
one and copied the record on the other branch. It is now typed as the sealed member, so the join holds the record
itself.

Fixes #1031
- A generic function handed a sum-typed element receives the node itself, so sort and the other array functions share the elements of a sum array like a record array

Fixes #1017
- Merge remote-tracking branch 'origin/master' into feat/is-same-record
- Merge origin/master into feat/is-same-record
- Merge pull request #1034 from Lin-Language/feat/is-same-record

A structural is keeps the value as the same record (#1030)
- Merge origin/master into fix/record-sharing
- A declared array or map return type that is the element type of a hidden parameter keeps the caller's element type

Refs #1035
- A function whose body stores a record of its own into an inline record parameter keeps the declared record type, so each call is judged as before: accepted for an exact caller, refused for a wider one

Refs #1035
- Merge pull request #1039 from Lin-Language/fix/return-highlighting

docs: colour return in the docs site's code examples
- Merge origin/master into fix/record-sharing
- Decide per parameter whether an inline record array or map keeps its declared type

An inline record array or map parameter carries the caller's element type unless its body can
store another record into it. A syntactic pass over the body (param_use) decides this per
parameter before anything is checked, so the module is no longer checked a second time with
declared types: a parameter keeps the hidden type only when every use of it is a read, an element
write, an alias, a return, or a call to a function that treats it the same way. Anything unknown
(including a name the body rebinds) gives it the declared type, and each call is then judged by
container_safety.

A local that holds a hidden parameter's record and is later given other records is typed as the
join of both, so the caller's record stays shared. A spread of the parameter into a new array
literal keeps the hidden type. A call result made from the parameter is tracked, so a write to a
copied element reached through filter, find or at is refused. A declared record return type that is
the type of the parameter, and is only ever the parameter, is the parameter's type.
- A local array of a hidden record parameter may be returned under its declared type or stored into through an alias

A declared array-of-record return that only ever returns the parameter, or a local array holding only
it, is the array of the caller's record type. A store of a record of its own through a second alias
of a local array joins the local's element type like a store through the local itself.
- Storing a wider inline record parameter into a container of the declared record is a compile error for that caller

A function that keeps its inline record parameter in an array or map whose elements are the declared
record (push, set, an element store) keeps a copy cut down to the declared fields when the caller's
record is wider, so a later write to the caller's record did not reach it. The call is now refused,
naming the caller's value, its type, the function and the operation. Exact callers work as before.
- An array literal with a spread of a record array keeps the spread elements (#1040)

The pointer-backed sealed array branch of MakeArray pushed the literal elements and never looked at the
spreads, so [...c0, { "v": 114 }] was just the literal and [...c0] was empty. The spreads are now
appended in position, and an element of another record layout is converted to the destination's record
instead of its pointer being copied.
- Per-parameter decisions, chains, both caller kinds, element var, spreads, cross-module, check time
- A declared record return binds the parameter the body returns, also through a function of the block that hands its argument back
- A stored inline record parameter is judged through the functions that pass it on; the return binding no longer clones the environment per block
- A stored inline record parameter is refused for a wider caller only when it lands in another parameter's container
- Refuse a call whose callee writes through a parameter that the call converts to a copy (#1036)

A record handed to a named record parameter of another layout is converted to a copy, so a write the
callee makes never reaches the caller. container_safety now reports it per call, naming the value, the
function, the parameter and the write, and suggests an inline record parameter or an explicit copy. Whether
a conversion copies comes from the lowering's own plan. An AnyVal narrowed to the record gets a warning.
- Share a written alias of a narrowed boxed value and store a record boxed into a union as the member it fits (#1037)

Inside a structural is arm of a boxed union or AnyVal, val v = value keeps the boxed value when v is written,
so the write reaches the real record. A record that flows into a union it is not a member of is converted to
the named member it fits, at the places a value flows in, so narrowing to that member shares it.
- A declared record return that may hand back an inline record parameter keeps the caller's record; array and map literal arguments of existing records, and records holding the parameter, share it
- Merge remote-tracking branch 'origin/fix/record-sharing' into fix/lost-writes
- A record-literal seed over an inline record array parameter joins with the caller's element type (#1041)

reduce with a record literal seed fixed the accumulator at the seed's record, so an element the callback
returned was converted to a copy and a write to the result was lost. The type parameter the seed fixes is
now the join of the seed and the hidden record when the callback returns it, as for a default-value join.
- Do not refuse a write through a function that takes the caller's record, and judge a narrowed array literal passed to a callback
- Merge remote-tracking branch 'origin/fix/record-sharing' into fix/lost-writes
- Refuse or warn about a write lost through a narrowed value in an array literal handed to a callback
- Scan with a record seed returns the caller's records; spec note on calls through unknown function values
- Test that named and inline union members are told apart through aliases and generics
- Merge pull request #1038 from Lin-Language/fix/record-sharing

Share records through arrays, maps, unions and sum arrays (#1035 #1031 #1017)
- Merge origin/master into fix/lost-writes
- A declared record return of an element of an array or map parameter keeps the caller's record (#1043)

The declared return type fixed the result to the parameter's record, so an element handed back to a wider caller was converted to a cut-down copy. The element type parameter now joins the result type, as for the parameter itself.
- Cut the cost of the copy checks: skip the narrowed-copy walk for modules that cannot have one, share function bodies, avoid cloning calls
- Word the callback write diagnostic like the call one
- A record put in a union stays the caller's record instead of a converted copy of the named member
- Warn when a narrowed union member may be a wider record handed to a function that takes a copy
- Keep a union parameter's record shared; refine the may-be-a-copy test for union origins
- Merge pull request #1047 from Lin-Language/fix/lost-writes

Refuse writes that land on a converted copy; share records in unions, seeds and element returns
- Refuse a write to a record converted into an array element; share a declared record return of a module value or call result; explain the sum parameter refusal
- Refuse a write to a copy that a function returns of a record it did not build
- Treat the elements of an array that received converted records as copies, and document the three cases
- Treat an array that does not start as a literal as possibly holding unconverted records
- Bind a declared inline record return to an imported value's type
- Tidy
- Test a variant stored in a sum array
- Merge remote-tracking branch 'origin/master' into fix/sum-unwind
- Merge remote-tracking branch 'origin/master' into fix/sum-unwind
- Merge pull request #1050 from Lin-Language/fix/sum-unwind

fix: release what a frame holds when a fault unwinds out of an async thunk (sum nodes, element stores, call boxes, closure release)
- Merge remote-tracking branch 'origin/master' into fix/lost-writes-2
- Accept stores into a declared named array as explicit copies, as for val v: Named = user
- Merge pull request #1051 from Lin-Language/fix/lost-writes-2

Closes #1044, closes #1048

### Performance

- **codegen**: Tag every flat scalar element access for TBAA and hoist array headers of fresh flat arrays
- Hoist flat-array data pointer past the bounds check and partially unroll scan loops
- **ir**: Phi operands are live only on their incoming edge
- Push a sum node into a tagged array without boxing it
- Sum arrays drop their elements through a generated loop and store sum literals and index writes without boxes
- Payload-less variants of an immutable sum are one immortal node
- Parse a substring's number in place instead of allocating the substring
- Read a sum's discriminant off its tag

### Refactor

- Index callees by reference; improve view diagnostics
## [2.0.2](https://github.com/Lin-Language/Lin/compare/v2.0.1...v2.0.2) - 2026-12-16

### Bug Fixes

- **codegen**: Unroll hint review fixes (scoped diagnostic handler, no overflow, leaf/budgeted nesting)
- **runtime**: Out-of-bounds array writes fault (#702)
- **check**: Memoise the sum-eligibility gate; recursive sums with literal-union fields compiled in minutes (CI slowdown)
- Dedupe anon-layout specialisation across import slots, unshare tagged array before in-place map rewrite, guard multi-Named nullable unroll
- Sum else-narrowed child reads, nullable-sum if/else null, recursive record narrowed child box leak (#707 #736 #548)
- **codegen**: Is Null on a raw packed record is false, not a tag read of its refcount word
- **codegen**: Decide is/has on raw packed records against TAG_RECORD; repack frozen arrays of immortal records
- Frozen rejects iterator/stream handles (#534); array reads are positive-only on every representation (#910)
- **generics**: Number literals adopt the instantiated type; kept generic originals keep the generics they call; nested generics calling their enclosing generic infer
- **check**: If-narrowing of record unions, nested generic fn bindings, AnyVal function-signature and union-slot checks (#976 #535 #552)
- **check**: Review fixes for #552/#976: return-direction check, std-callee exemption, inline union tag test, keep ?? on narrowed variant reads
- **check**: Reject unanchored generic function values in check; function values and lambdas with an AnyVal signature crossing are no longer assignable to concrete function types (#552, #535)
- Deterministic default-descriptor emission order, pid-unique stdlib test temp paths, unique bench_ab scratch dir
- **check**: Close remaining #984/#788/#552 gaps
- Thread-global check holes (renamed spawn imports, factory/record/array thunks, closure over var), var cell leak after if-valued val, user Error-shaped sum variants
- Closure-over-var hazard inspects only the returned closure, resolve std/async aliases by binding, follow returned named functions; Error-shaped sum variant tests
- **ir**: Narrow a nullable-record object-pattern scrutinee to the resolved sealed record by an alias Bind
- Resolve merge with master
- **bench**: Apply upstream RAPTOR changes since 1f7c196; drop the Python port
- Record-array views with a different layout, fresh records beside anon params, [o, o] sharing, negative literal into unsigned
- Fix merge
- **check**: Thread-check cache invalidation, pipeline stages, closure-var and cycle exports; AnyVal string-literal unions checked by membership
- Anon-layout specialisation keeps the caller's record through joins and results, so writes reach every alias (#983)
- Anon-spec partial record results open through their descriptor; supersede the declared-type retention of fresh values (#983)
- **check**: Off-thread reads of module aggregates are allowed only when never mutated (#788)
- **check**: Thread-read analysis fails closed on call-built aliases and closures (#788)
- **check**: Check function values nested in array/record literals for AnyVal signature crossings

### Documentation

- Static arrays and the unroll hint are a PERFORMANCE entry, not an ADR
- Regenerate stdlib pages for unique NaN note

### Features

- **examples**: A small 3D game rendered with Vulkan through SDL3
- **ffi**: Link foreign libraries from imported modules, add std/process sourceDir/executableDir

### Other

- Merge origin/master
- Merge pull request #959 from Lin-Language/feat/example-vulkan-game

feat(examples): a small 3D game rendered with Vulkan through SDL3
- Merge remote-tracking branch 'origin/master' into perf/analytics-flat-sortperm
- Merge origin/master into perf/analytics-flat-sortperm
- Merge origin/master into perf/analytics-flat-sortperm

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge remote-tracking branch 'origin/perf/analytics-flat-sortperm' into perf/analytics-flat-sortperm
- Merge pull request #963 from Lin-Language/perf/analytics-flat-sortperm

perf: typed flat reads of runtime-returned scalar arrays; flat sort permutation
- Merge remote-tracking branch 'origin/master' into perf/static-arrays
- Merge remote-tracking branch 'origin/master' into perf/static-arrays
- Merge remote-tracking branch 'origin/master' into perf/static-arrays
- Merge origin/master; static arrays and unroll hint in the PERFORMANCE catalogue
- Merge pull request #961 from Lin-Language/perf/static-arrays

perf(codegen): static numeric arrays and unrolled constant-trip tail loops
- Merge pull request #964 from Lin-Language/fix/702-oob-write

fix(runtime)!: out-of-bounds array writes fault (#702)
- Merge pull request #962 from Lin-Language/chore/960-anyval-naming

refactor: name the dynamic type AnyVal in comments and locals (#960)
- Merge pull request #970 from Lin-Language/fix/ci-slow-sum-eligible

fix(check): memoise the sum-eligibility gate (CI got 15-20x slower)
- Merge pull request #973 from Lin-Language/test/consolidate

test: consolidate and clean up the test suite
- Merge pull request #974 from Lin-Language/test/fold-cases

test: fold single-program tests into batched multi-case programs
- Merge origin/master into perf/bytecode-levers
- Merge pull request #971 from Lin-Language/ci/github-hosted-fast

ci: move to GitHub-hosted runners and speed up the pipeline
- Merge remote-tracking branch 'origin/master' into perf/bytecode-levers
- Merge origin/master into bugbatch/records-anon
- Merge pull request #969 from Lin-Language/bugbatch/records-anon

fix: anon-layout specialisation and recursive-record follow-ups
- Merge remote-tracking branch 'origin/master' into bugbatch/sums-match
- Merge origin/master into bugbatch/sums-match
- Merge pull request #972 from Lin-Language/bugbatch/sums-match

Sums/match: else-narrowed sum child reads, nullable-sum if/else null, recursive record child box leak
- Merge remote-tracking branch 'origin/master' into perf/small-A
- Merge remote-tracking branch 'origin/master' into perf/small-A
- Merge remote-tracking branch 'origin/master' into perf/small-B
- Merge remote-tracking branch 'origin/master' into perf/small-C
- Merge branches 'perf/small-B' and 'perf/small-C' into perf/small-A
- Merge remote-tracking branch 'origin/master' into perf/small-A
- Merge origin/master into perf/small-A
- Merge origin/master into perf/small-A
- Merge pull request #965 from Lin-Language/perf/small-A

perf: parseInt fast path, inline record-pointer push, immortal constant records
- Merge origin/master into bugbatch/frozen-negindex
- Merge pull request #968 from Lin-Language/bugbatch/frozen-negindex

fix: frozen on iterators (#534) and positive-only array reads on every representation (#910)
- Merge origin/master into perf/bytecode-levers
- Merge origin/master
- Merge origin/master
- Merge pull request #975 from Lin-Language/bugbatch/generics

fix(generics): Number literals adopt the instantiated type; mutual and nested generic recursion
- Merge remote-tracking branch 'origin/master' into perf/bytecode-levers
- Merge pull request #977 from Lin-Language/perf/bytecode-levers

perf(codegen): bytecode levers: zext array index, sum switch without range check, hoisted array header loads
- Merge pull request #978 from Lin-Language/batch2/tooling

fix: deterministic IR emission order, race-free stdlib test temp paths, unique bench_ab scratch dir
- Merge remote-tracking branch 'origin/master' into batch2/checker-types
- Merge pull request #980 from Lin-Language/batch2/checker-types

fix(check)!: record-union if-narrowing, generic fn values, AnyVal function/union boundary checks (#976 #535 #552)
- Merge remote-tracking branch 'origin/master' into batch2/concurrency-leaks
- Merge origin/master into batch2/concurrency-leaks

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge pull request #979 from Lin-Language/batch2/concurrency-leaks

fix: thread-global check holes, var-cell leak after if-valued val (#956), error-shaped sum variants
- Merge pull request #981 from Lin-Language/perf/batch

perf(ir): object-pattern match over a nullable record reads fields directly (#564)
- Merge pull request #985 from Lin-Language/chore/vulkan-game-cleanup

refactor(examples): tidy the vulkan_game example
- Merge origin/master
- Merge pull request #988 from Lin-Language/chore/raptor-upstream

fix(bench): apply upstream RAPTOR changes since 1f7c196; drop the Python port
- Revert the anon-spec fresh-record data-flow substitution (#577 item 2, deferred to #983); pin param-alias write aliasing
- Restore the anon-spec fresh-record substitution (#577 item 2); pin the mixed-join copy until #983
- Merge origin/master
- Merge origin/master into fix/bugs3-remaining

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge pull request #982 from Lin-Language/fix/bugs3-remaining

fix: record-array views, fresh records beside anon params, [o, o] sharing, negative literal diagnostic
- Merge remote-tracking branch 'origin/master' into close1/checker-flaky
- Merge remote-tracking branch 'origin/master' into perf/596-unique-records
- Merge branch 'master' into perf/596-unique-records
- Merge branch 'master' into perf/596-unique-records
- Merge remote-tracking branch 'origin/perf/596-unique-records' into perf/596-unique-records
- Merge pull request #989 from Lin-Language/perf/596-unique-records

perf: typed structural hash for unique over record arrays
- Merge remote-tracking branch 'origin/master' into close1/checker-flaky
- Merge pull request #990 from Lin-Language/close1/checker-flaky

fix(check)!: close #984, #788 and #552 remaining gaps
- Merge pull request #991 from Lin-Language/fix/983-shared-record-views

fix: anon-spec records share storage through joins and results (#983)
- Merge pull request #993 from Lin-Language/fix/992-nested-fn-crossing

fix(check)!: check nested function values in literals for AnyVal crossings
- Merge pull request #994 from Lin-Language/feat/ffi-paths

ffi: transitive foreign libraries, file-relative paths, sourceDir/executableDir
- Merge remote-tracking branch 'origin/master' into fix/788c-readonly-aggregates
- Merge pull request #996 from Lin-Language/fix/788c-readonly-aggregates

fix(check)!: off-thread reads of module aggregates are allowed only when never mutated (#788)
- Merge pull request #997 from Lin-Language/chore/release-2.0.2

chore: release v2.0.2

### Performance

- Typed flat reads of runtime-returned scalar arrays; flat sort permutation
- **codegen**: Static numeric arrays and unrolled constant-trip tail loops
- **codegen**: Ignore LLVM loop-unroll warnings; docs, ADR-149, snapshots
- **codegen**: Clamp the Int32 index bound, trap in verifier modes, require full variant coverage, call-site dereferenceable
- **runtime**: ASCII-digit fast path for parseInt32/64, parseUInt32/64 and tryParse variants
- **codegen**: Inline push for pointer-backed record arrays
- **codegen**: Constant record literals of immutable layouts are immortal statics
- **codegen**: Constant record literals of immutable layouts are immortal statics (fix transfer size, tests)
- **ir**: Match object patterns over a nullable record read fields without boxing the scrutinee
- **runtime**: Typed structural hash for unique over record arrays

### Refactor

- Name the dynamic type AnyVal in comments and locals (#960)
- **examples**: Tidy the vulkan_game example
## [2.0.1](https://github.com/Lin-Language/Lin/compare/v2.0.0...v2.0.1) - 2026-12-14

### Bug Fixes

- **check**: The key of an index on a nullable map is checked against the map's key type (#580)
- Imported modules do not infer parameter signs from the calls they contain
- **vscode**: Address review of no-launch.json run/debug
- **codegen**: ArrayAllocateFilled boxes a raw nullable-record fill (#702)
- **codegen**: A runtime string key on a nullable sealed record reads the field (#568)
- **ir**: A runtime-key read on a nullable sealed record is a fresh owned box (#568)
- **codegen**: No zero result for a null nullable-record receiver; redundant-read treats the read as fresh (#568)
- **mono**: Prune is-arms of a different numeric type (#542)
- **check**: A self-call re-instantiates the callee's type parameters with fresh variables (#711)
- **check**: ~x in a generic Number body is typed as the operand (#574)
- **ir**: A record read out of a typed map is a fresh projection the read owns (#544)
- **ir**: A record carried round a self tail call keeps its stack slot only where nothing can still read the old value
- **check**: Ordering comparisons are rejected on non-ordered types (#540)
- **ir**: Build a tail-recursive function's base-arm record literal sealed
- **ir**: A heap all-scalar record a tail call stores into a parameter slot is released
- **codegen**: ArrayAllocateFilled with a sum-node fill stores keep-packed slots
- **ir**: A narrowed field read under a union result is coerced, not boxed by the read (#577)
- **ir**: The cells of captured vars are released ahead of a self tail call
- **ir**: Reading a record-typed field of an open record is a fresh read
- **lower**: Pass an array-alias parameter of a forward-declared callee unboxed (#919)
- **lower**: Resolve every unresolved alias parameter of a forward-declared callee (#919)
- Resolve the records.rs merge of the two #917 tests
- **bench**: Refresh the shared runtime archive in compare.sh
- **parse**: Reject stray delimiters in function parameter lists (#928)
- **check**: Explain callback return-type mismatches, show aliases by name, hint flatMap (#931)
- **fmt**: Keep string literals as written (#894)
- **codegen**: Deep reprojection uses a worklist, not recursion (#527)
- **codegen**: Runtime faults report file:line:col (#892)
- **codegen**: Only embed a fault location in the function it was resolved for (#892)
- **check**: Reject non-integer array indexes (#891)
- **check**: Reject non-integer array index in index assignment (#891)
- **range**: Range with step 0 faults (#930)
- Lin.h LinString matches the runtime layout; reject String return on foreign fns (#951, #952)
- **test**: A runtime fault fails only the running test (#893)
- Type timeout as Promise<T | Null> to match its runtime and spec (#950)
- **stdlib**: Sum/product reject non-numeric element types (#929)
- **stdlib**: Keep Number[] callers of sum/product working (#929)
- Lin_unbox_bool reads null as false so Boolean | Null && / || operands don't segfault (#949)

### Documentation

- Describe the single pass pipeline; refresh the infer_conventions comment
- Bytecode re-measured on current master
- The static is verifier
- **codegen**: Keep each TCO release helper's doc comment on its own function
- **compiler**: Describe the widened sum-array trust rule
- **performance**: Sum-array unchecked reads, measurements and reach
- Restructure DECISIONS.md (language design) and PERFORMANCE.md (optimisation catalogue + benchmarking)
- PERFORMANCE 5.36 literal-union erasure measurements
- Delete working docs (findings, briefs, port notes, fixed-issue logs) and the obsolete sealed-record harness
- DECISIONS.md keeps only language design; implementation ADRs move to PERFORMANCE.md and COMPILER.md design notes; full optimisation catalogue; review fixes
- Regenerate stdlib site pages (#930)
- Bring SPECIFICATION.md and MEMORY_MANAGEMENT.md up to date with the compiler
- Lit_erase in the pass list; parameter-list delimiters
- **memory**: Promise and handle refcounting
- **spec**: Non-integer index is a compile error, range step 0 faults, fault locations
- **spec**: A runtime fault fails only the running test (#944)
- **spec**: List test bodies among fault boundaries
- DECISIONS.md holds only language-design ADRs (renumbered 001-049); PERFORMANCE.md is the optimisation catalogue and benchmarking guide; delete working docs
- Restore lost rules, rationale and limitations; fix misdirected and half-rewritten ADR references; regression tests for the docs-builder workarounds and the for-over-heap-array leak

### Features

- **vscode**: Install CodeLLDB alongside the extension via extensionPack
- **vscode**: F5 / Ctrl+F5 / run button work on .lin files with no launch.json
- **string**: Add stripIndent and stripMargin (#897)

### Other

- Merge pull request #890 from Lin-Language/ci/vscode-extension-publish

ci: publish the VS Code extension only on stable releases and extension changes, with its own version
- Merge pull request #895 from Lin-Language/feat/vscode-codelldb-extension-pack

feat(vscode): install CodeLLDB alongside the extension via extensionPack
- Merge pull request #896 from Lin-Language/fix/shared-rc-adopt-test-garbage

test(runtime): adopt real elements in the shared-array test, not uninitialised slots
- Merge remote-tracking branch 'origin/master' into fix/580-float-key-int-map
- Merge pull request #879 from Lin-Language/fix/580-float-key-int-map

fix(check): the key of an index on a nullable map is checked against the map's key type (#580)
- Merge origin/master into perf/597-one-pipeline
- Merge origin/master into perf/597-one-pipeline
- Merge remote-tracking branch 'origin/master' into perf/597-one-pipeline
- Merge pull request #827 from Lin-Language/perf/597-one-pipeline

perf: one IR pass pipeline for the entry module and imports
- Merge pull request #898 from Lin-Language/feat/vscode-f5-no-launch-json

feat(vscode): F5 / Ctrl+F5 / run button work on .lin files with no launch.json
- Merge pull request #899 from Lin-Language/fix/702-arrayalloc-nullable-record

fix(codegen): arrayAllocateFilled over a nullable sealed record (#702 item 1)
- Merge remote-tracking branch 'origin/master' into fix/568-nullable-record-runtime-key
- Merge remote-tracking branch 'origin/master' into fix/568-nullable-record-runtime-key
- Merge pull request #878 from Lin-Language/fix/568-nullable-record-runtime-key

fix(codegen): a runtime string key on a nullable sealed record reads the field (#568)
- **mono**: Prune is-arms of a different numeric type (#542), untested
- Merge remote-tracking branch 'origin/master' into fix/542-numeric-is-arm
- Merge pull request #900 from Lin-Language/fix/542-numeric-is-arm

fix(mono): prune is-arms of a different numeric type (#542)
- Merge origin/master into fix/574-unary-generic-number

# Conflicts:
#	crates/lin/tests/integration_topics/generics.rs
- Merge pull request #901 from Lin-Language/fix/574-unary-generic-number

fix(check): ~x in a generic Number body follows the instantiated width (#574)
- Merge origin/master into fix/711-t-changing-self-call

# Conflicts:
#	crates/lin/tests/integration_topics/generics.rs
- Merge pull request #902 from Lin-Language/fix/711-t-changing-self-call

fix(check): reject a T-changing self-call against the declared return (#711 item 2)
- Merge pull request #903 from Lin-Language/fix/544-open-record-map-read-leak

fix(ir): a record read out of a typed map is a fresh projection the read owns (#544)
- Review fixes
- Merge pull request #905 from Lin-Language/fix/540-ordering-non-ordered

fix(check)!: reject ordering comparisons on non-ordered types (#540)
- Merge pull request #907 from Lin-Language/perf/881-parallel-mod

perf(bench): parallel uses % for the parity test, like the other ports
- Merge remote-tracking branch 'origin/master' into perf/885-copy-records
- Merge pull request #904 from Lin-Language/fix/881-tco-literal-cliff

fix(ir): build a tail-recursive function's base-arm record literal sealed
- Merge remote-tracking branch 'origin/master' into perf/881-positive-only-writes
- Merge pull request #909 from Lin-Language/perf/881-positive-only-writes

perf(codegen)!: array writes are positive-only
- Merge remote-tracking branch 'origin/master' into perf/885-copy-records

# Conflicts:
#	benchmarks/ir-snapshots/compare__bytecode__bytecode.txt
- Merge remote-tracking branch 'origin/master' into perf/882-pairs-static-is
- Merge remote-tracking branch 'origin/master' into perf/882-pairs-static-is
- Merge pull request #911 from Lin-Language/perf/882-pairs-static-is

perf(codegen): pairs as scalars, static `is` on unions, shell-free pair construction
- Merge remote-tracking branch 'origin/master' into perf/885-copy-records

# Conflicts:
#	docs/COMPILER.md
- Merge pull request #906 from Lin-Language/perf/885-copy-records

perf(ir): infer record immutability and hold immutable all-scalar records by value
- Merge pull request #913 from Lin-Language/fix/arrayallocfilled-sum-fill

fix(codegen): arrayAllocateFilled with a sum-node fill stores keep-packed slots
- Merge remote-tracking branch 'origin/master' into fix/885-copy-tailcall-leaks-wt
- Merge remote-tracking branch 'origin/master' into fix/577-anon-spec-literals
- Merge pull request #915 from Lin-Language/fix/577-anon-spec-literals

fix(ir): no leak reading a union field through an anon-record param specialisation (#577 item 3)
- Merge remote-tracking branch 'origin/master' into fix/885-copy-tailcall-leaks-wt
- Merge pull request #916 from Lin-Language/fix/885-copy-tailcall-leaks

fix(ir): a heap all-scalar record a tail call stores into a parameter slot is released
- Merge origin/master into perf/883-stage2
- Merge pull request #918 from Lin-Language/perf/883-stage2

perf(codegen): unchecked element reads of provably packed sum arrays
- Merge remote-tracking branch 'origin/master' into perf/884-typed-closure-entry
- Merge remote-tracking branch 'origin/master' into fix/917-tailcall-cell-leak
- Merge pull request #921 from Lin-Language/fix/917-tailcall-cell-leak

fix(ir): the cells of captured vars are released ahead of a self tail call
- Merge remote-tracking branch 'origin/master' into perf/884-typed-closure-entry
- Merge remote-tracking branch 'origin/master' into fix/917-open-record-read-leak
- Merge origin/master into fix/917-open-record-read-leak

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge pull request #922 from Lin-Language/fix/917-open-record-read-leak

fix(ir): reading a record-typed field of an open record is a fresh read
- Merge remote-tracking branch 'origin/master' into perf/884-typed-closure-entry
- Merge remote-tracking branch 'origin/master' into fix/919-int32-param-null
- Merge remote-tracking branch 'origin/master' into fix/919-int32-param-null
- Merge pull request #923 from Lin-Language/fix/919-int32-param-null

fix(lower): pass alias-typed params of forward-declared callees unboxed (#919)
- Merge branch 'fix/917-tailcall-cell-leak' into ci/asan-leak-detection-everywhere
- Merge remote-tracking branch 'origin/master' into ci/asan-leak-detection-everywhere
- Merge pull request #924 from Lin-Language/ci/asan-leak-detection-everywhere

ci: run the stdlib/examples and adversarial ASan steps with leak detection on
- Merge remote-tracking branch 'origin/master' into perf/884-seal-audit
- Merge remote-tracking branch 'origin/master' into perf/884-seal-audit
- Merge pull request #927 from Lin-Language/perf/884-seal-audit

perf(array): specialise sort, reverse, unique, take, drop, filter, slice and chunk over record arrays
- Merge remote-tracking branch 'origin/master' into perf/884-typed-closure-entry
- Merge branch 'master' into perf/884-typed-closure-entry
- Merge branch 'master' into perf/884-typed-closure-entry
- Merge remote-tracking branch 'origin/perf/884-typed-closure-entry' into perf/884-typed-closure-entry
- Merge remote-tracking branch 'origin/master' into perf/884-groupby-typed
- Merge remote-tracking branch 'origin/master' into perf/884-groupby-typed
- Merge origin/master into perf/884-groupby-typed
- Merge origin/master into perf/884-groupby-typed

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	crates/lin/tests/integration_topics/arrays.rs
- Merge remote-tracking branch 'origin/perf/884-groupby-typed' into perf/884-groupby-typed
- Merge pull request #926 from Lin-Language/perf/884-groupby-typed

perf(array): groupBy keeps record groups typed end to end
- Merge origin/master into perf/884-typed-closure-entry
- Merge pull request #925 from Lin-Language/perf/884-typed-closure-entry

perf(closures): typed closure entry for packed-record parameters
- Merge pull request #932 from Lin-Language/chore/bench-500ms

chore(bench): run every compare workload for at least 500 ms
- Merge pull request #935 from Lin-Language/fix/928-stray-bracket-params

fix(parse): reject stray delimiters in function parameter lists (#928)
- Merge remote-tracking branch 'origin/master' into docs/decisions-performance-rewrite
- Merge remote-tracking branch 'origin/master' into perf/920-literal-unions
- Merge remote-tracking branch 'origin/master' into perf/920-literal-unions
- Merge pull request #934 from Lin-Language/perf/920-literal-unions

perf(ir): hold integer- and string-literal unions as Int32 / String (ADR-148)
- Merge origin/master (ADR-148) into docs/decisions-performance-rewrite
- Merge pull request #937 from Lin-Language/fix/931-callback-return-diag

fix(check): explain callback return-type mismatches, show aliases by name, hint flatMap (#931)
- Merge pull request #940 from Lin-Language/fix/894-fmt-strings

fix(fmt): keep string literals as written (#894)
- Merge pull request #943 from Lin-Language/fix/520-rc-cleanups

refactor(ir): share the scalar release predicate with codegen; assert the map-store borrow (#520)
- Merge pull request #945 from Lin-Language/perf/486-const-field-names

perf(codegen): record field names are compile-time constants in descriptors (#486)
- Merge pull request #942 from Lin-Language/fix/527-reproject-worklist

fix(codegen): deep reprojection uses a worklist, not recursion (#527)
- Merge pull request #946 from Lin-Language/fix/892-fault-locations

fix(codegen): runtime faults report file:line:col (#892)
- Merge remote-tracking branch 'origin/master' into docs/decisions-performance-rewrite
- Merge origin/master into fix/891-array-index
- Merge pull request #941 from Lin-Language/fix/891-array-index

fix(check): reject non-integer array indexes (#891)
- Merge origin/master into fix/930-range-step-zero

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #938 from Lin-Language/fix/930-range-step-zero

fix(range): range with step 0 faults (#930)
- Merge remote-tracking branch 'origin/master' into docs/decisions-performance-rewrite
- Merge pull request #947 from Lin-Language/docs/decisions-performance-rewrite

docs: restructure DECISIONS.md (language design) and PERFORMANCE.md (optimisation catalogue + benchmarking)
- Revert "Merge pull request #947 from Lin-Language/docs/decisions-performance-rewrite"

This reverts commit 9ed5f45661fe8df7ea981f634c15b40e39520ac1, reversing
changes made to b9717f72921a8cb052bc5f9f149a3efaad9a34d1.
- Merge pull request #957 from Lin-Language/revert/947

Revert "docs: restructure DECISIONS.md and PERFORMANCE.md" (#947)
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge remote-tracking branch 'origin/master' into feat/897-strip-indent
- Merge pull request #939 from Lin-Language/feat/897-strip-indent

feat(string): add stripIndent and stripMargin (#897)
- Merge pull request #955 from Lin-Language/fix/951-952-ffi-string

fix: lin.h LinString layout and String return on foreign fns (#951, #952)
- Merge origin/master into docs/spec-memory-current (#939, #955)
- Merge branch 'master' into fix/893-test-fault
- Merge branch 'master' into fix/893-test-fault
- Merge branch 'fix/893-test-fault' of github.com:Lin-Language/Lin into fix/893-test-fault
- Merge pull request #944 from Lin-Language/fix/893-test-fault

fix(test): a runtime fault fails only the running test (#893)
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge pull request #954 from Lin-Language/fix/950-timeout-error

fix: timeout is typed Promise<T | Null> to match runtime (#950)
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge origin/master; timeout is Promise<T | Null> (#954)
- Merge remote-tracking branch 'origin/master' into fix/929-numeric-fold-generic
- Merge branch 'master' into fix/929-numeric-fold-generic
- Merge remote-tracking branch 'origin/fix/929-numeric-fold-generic' into fix/929-numeric-fold-generic
- Merge origin/master into fix/929-numeric-fold-generic

# Conflicts:
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge pull request #936 from Lin-Language/fix/929-numeric-fold-generic

fix(stdlib)!: sum/product reject non-numeric element types (#929)
- Merge origin/master into fix/949-bool-null-and

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #953 from Lin-Language/fix/949-bool-null-and

fix: Boolean | Null operand of && / || segfaults on null (#949)
- Merge remote-tracking branch 'origin/master' into docs/spec-memory-current
- Merge remote-tracking branch 'origin/master' into docs/adr-renumber
- Merge pull request #958 from Lin-Language/docs/adr-renumber

docs: renumber DECISIONS.md to language-design ADRs only; PERFORMANCE.md becomes the optimisation catalogue (redo of #947)
- Merge origin/master (#958 ADR renumbering) into docs/spec-memory-current
- Merge pull request #948 from Lin-Language/docs/spec-memory-current

docs: bring SPECIFICATION.md and MEMORY_MANAGEMENT.md up to date with the compiler
- Merge pull request #889 from Lin-Language/release/next

chore: release v3.0.0
- Merge remote-tracking branch 'origin/master' into perf/bytecode-zext-index
- Merge origin/master into perf/bytecode-sum-switch
- Merge branch 'perf/bytecode-sum-switch' into perf/bytecode-zext-index
- Merge pull request #966 from Lin-Language/chore/release-2.0.1

chore: release v2.0.1

### Performance

- Run the full post-lowering pass pipeline on imported modules
- **ir**: Infer record immutability whole-program (#885, ADR-146)
- **ir**: Hold immutable all-scalar records and sums by value (#885, ADR-147)
- **bench**: Parallel uses % for the parity test, like the other ports
- **codegen**: Array writes are positive-only
- **codegen**: Pairs merge as scalars, static `is` on unions, records enter a pair without a box
- **codegen**: One runtime release call per pair release site
- **closures**: Typed closure entry for packed-record parameters
- **codegen**: Unchecked element reads of index-only module sum-array literals
- **codegen**: Trust element reads of sum arrays built by map/push, locals, and read-only callees
- **closures**: Release a closure with a plain count above one inline
- **array**: Sort, reverse, unique, take, drop, filter, slice and chunk specialise over record arrays
- **array**: GroupBy keeps record groups typed end to end
- **ir**: Hold integer- and string-literal unions as Int32 / String after checking (WIP, #920)
- **ir**: ADR-148 and docs for literal-union erasure; re-bank snapshots
- **codegen**: Record field names are compile-time constants in descriptors (#486)
- **codegen**: Zero-extend the Int32 array index on the in-bounds path
- **stdlib**: Number[] product seeds without slicing (#929)
- **codegen**: Exhaustive sum match dispatches through a switch with no tag range check
- **codegen**: Hoist array header loads out of loops that cannot resize the array
- **codegen**: Keep immutable globals reachable through the runtime when their slot is folded away

### Refactor

- One post-lowering pass pipeline for the entry module and imports
- Name the closure release guard
- **ir**: Share the scalar release predicate with codegen; assert the map-store borrow (#520)
## [2.0.0](https://github.com/Lin-Language/Lin/compare/v1.3.0...v2.0.0) - 2026-12-13

### Bug Fixes

- Nullable-sum param leak and fromJson narrowing into S | Null
- Three ASan findings (double free in recursive record array literal, CSE'd fresh nullable-record map read, sumnode_null test misuse)
- Address #162 review — NS captures, merge ownership, layout identity, #163 guard
- Tail-call arg leak: drop old slot +1 for fresh args and returned loop-owned params
- Mark tail-call args fresh only when they carry their own +1; add nullable param tests
- Exclude fresh sealed-record dynamic-key reads from the scalar|Null CSE shortcut
- Crash cluster (#194 #182 #183 #177 #181)
- PR #203 review follow-ups
- Leaks in reduce heap seeds, recursive-record array index, local closures
- Address #199 review - RC regressions in the leak fixes
- **check**: Exhaustiveness, generic nullable inference, empty-array elements, string escapes
- Numeric representation cluster (fromJson floats, union literals, wide literal arithmetic)
- Address #198 review (sum arm/slot/map ownership, alias registry identity, iterative drops)
- Address #205 review (narrow-int flat decode, wide negative literals, float-union literal, suffix carve-out, bounds_elide)
- **check**: Address #209 review (name-scoped coverage, binding policy, escapes, spread slot)
- **ir**: Keep union-leftover bindings first-wins; restrict widening to X | Null
- Nullable sealed record (P | Null) raw-vs-boxed mismatches at boundaries
- PR #200 review - recursive Named|Null stores, tag-checked projection, boxed-repr clone, array literal ownership
- Unsealable recursive record self-field read (#208); is <Record> requires exact numeric tags (#207)
- Address #217 review (keep-packed return only for sum-declared closures, single field evaluation, dynamic readers)
- Leak cluster 2 (#201, #202, #204; pins #185 and #170 map)
- Recursive sub-unions use the full sum's children (#163)
- Address #215 review (closure captures, Named-param resolution)
- Box sum args of indirect closure calls; keep same-named local closures distinct
- Nested sum literal crash (#216), narrowed-sum match leak (#213), papp/call_body_closure leaks (#214)
- Reduce with a fresh sealed-record seed leaks one struct per call
- **check**: Don't let a same-named local recursive type cover an imported one in match exhaustiveness
- Six sum/record edge cases (Fixes #224)
- Address #223 review (layout-keyed record aliases, no double shell free, sub-union reads, no name lookup for record slots)
- Key the union-alias registry structurally, not by bare name (#224)
- Refcount promises so async() no longer leaks (async half of #170)
- Wrap signed MIN / -1 and mask shift amounts (no LLVM UB)
- Make mutable containers invariant in numeric element type (ADR-102)
- Make record fields invariant in numeric type (ADR-104)
- Release Shared/Stream array elements; own union results of closure calls
- Crash/UAF cluster (sort, chunk/zip/partition, reduce, frozen, int-keyed fromJson)
- Address #255 review (reduce alias, int-key sets, nested sum coerce, frozen N|Null)
- Checker false rejections (round 3 invariance regressions and others)
- Review follow-ups for checker false-rejection fixes
- Deep-validate 'is' on int-keyed maps; clear error for inline int-literal map keys
- Leak cluster r3 (#250 #240 #242 #243 #237 #238) and dense-map OOB read (#256)
- Zip/mapValues over record collections and cross-kind equality
- Leak cluster round 4 (indirect sealed closure args, readStream stream node, sealed-record iter/object helpers)
- Nullable-record (R | Null) raw-vs-boxed boundary bugs
- Review follow-ups for nullable-record boundaries
- Push/concat over packed record arrays through AnyVal[] / generic params
- Stream capture double free, promise on failed-open stream, stale promise unregister
- Alias-import identity for colliding recursive sums, structural is-arm coverage, lines() CRLF, Error path
- Address #282 review - revert Error path field and import rename
- Split("") splits into code points instead of yielding boundary empties
- **raptor**: Make the typed port compile, test and format cleanly; gate it in CI
- Append/prepend/unique over a frozen record array yield a mutable 0xFD array; restore RAPTOR comments; docs
- Declaration tag from resolved identity, no global decl table, LSP identity model, display names in diagnostics
- Key imports by canonical module identity, not the importer's spelling (#296)
- Collision-free module symbol prefixes, real-directory resolution, root-relative keys for bare entry names (#296 review)
- Re-project a boxed branch value merging into a sum type (#302)
- Box a sum-typed return in the boxed-ABI wrapper; docs
- Refcounted var cells and leaked closure captures / merges (#290, simplification stage 6a)
- Review follow-ups for refcounted cells (#306)
- Remaining #290 leaks, #292 double free, callback-parameter convention analysis (simplification stage 6b)
- Release a moved map result only for retaining boxes, not in push_output (stage 6b)
- M | Null -> M narrowing unboxes only a TAG_MAP box (review of #307)
- Over-releases in the leak fixes (review of #308)
- **fmt**: Keep comments inside multi-line type bodies and object literals (#288)
- **fmt**: Review fixes for #288 (inline paths, second trailing comment, generic commas)
- Frozen() of a boxed union returns its own box; map callback R | Null literal leak (#281)
- Restrict owned-box Coerce rule to sealed/fresh sources; document frozen box ownership (#311 review)
- AnyVal-to-flat-array coercion ownership (#309)
- Own AnyVal unbox results to map params; no escape alias for Fresh unbox (#309 follow-up)
- Convert a tagged AnyVal array to flat in place so callee writes reach the caller (#313)
- Revert in-place AnyVal array conversion; document copy semantics (#313)
- Second review of #314 (tagged by-name reads, descriptor identity, closure transfer, anon-object slots, yaml stringifyAll)
- Explicit numeric cast for mixed-width range bounds; drop declared-repr exemption (#299)
- An entry module imported back by a dependency is compiled once (#298)
- Lazy once-guarded init for entry globals; thread-private copies from entry val wrappers (#298 review)
- Thread-safe once-init, lazy destructuring, borrowed importer reads of entry vals (#298 review 2)
- Acquire load / release store for once-init done flags (arm64 ordering, #298)
- Fix merge: restore closing brace

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- #320 review (layout-eq carry, same-field-set join, compile errors for absent/runtime-key writes, runtime-key box by repr and kind check, fromJson at every level, CSE escapes, rc_exact)
- A packed record boxed into a union holding its own layout escapes (stack-use-after-return)
- #320 second review (escape gate shared with codegen, nested descriptor key, closed key sets, open params, CSE through Coerce, runtime-key write kinds)
- Store_field_slot ownership from the conversion table, project boxed into nullable-record slots, guard map_force on raw nullable, release owned box in intlit paths (#325 review)
- Fix #326: records with int-literal-union or sum-typed fields are array-packable; field writes through a boxed array element reach the element

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- By-name projection of a sum field is a fresh +1 (leak), nested-record slot assert, ByName coverage in the projection test (#327 review)
- Fix #329 review: pack sum fields from boxed sources (projector in the named descriptor), boxed-element writes through the dynamic path (TAG_RECORD, nested chains, key/value first)

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Fix #330: fused boxed-array field read handles TAG_RECORD elements and only fires for scalar/String/Array fields

A nullable-record field read from a boxed array of mutually recursive records returned the raw map-slot box where a sealed pointer was expected, and a TAG_RECORD element read back as Null/0.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Fix #331 review: null-safe scalar unbox in the fused boxed-array read, record_read_i64 for TAG_RECORD scalars, re-allow Map/FixedArray/Function/Object fields

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- TCO heuristic frees borrowed entry values (#337); exact-verifier findings over RAPTOR (#338)
- Redundant_read reused reads of a mutable module slot / cell across assigning calls (#344)
- Redundant_read drops all cached reads at any call that can run code or mutate (#344 review)
- Fix leaks and a crash in the generic wrapper / nullable-record paths (#354 #355 #348 #368 #370 #371)

- #354/#368: a sealed-record element read out of an open record field / boxed tuple is a fresh +1 projection (open_object_sealed_read; the
  destructuring statement registers it owned)
- #355: a match whose arms are null or a re-read of the T|Null scrutinee owns its merge result
- #348: a boxed-union match result with a T|Null record arm: the arm's retaining box owns its own +1, scalar and null arms are fresh boxes
- #370: a sealed record boxed into a union merge (if/match): the box's +1 is independent, the branch releases its own reference
- #371: an open-record field read whose result is T|Null is projected into the raw nullable struct (codegen) and seeded NullableRecord (repr)
- tests: leak/ASan differential tests per bug; #349 is clean with the pass on (default path still leaks)
- Report diagnostics from string interpolation expressions instead of compiling them to null
- **fmt**: Keep a string interpolation on one line
- **std/string**: PadStart/padEnd with an empty pad returned a division-by-zero error
- **fmt**: Empty object types/patterns as {}, re-escape control characters; docs regenerated; review follow-ups
- Enforce arity for all-AnyVal functions (#347); fix NO_OPT verifier error for Never-typed callback params (#350)
- Explicit opaque marker for bare Function type; user-facing arity error after specialisation; trap Never-param wrapper
- OR opaque marker in joins, same-arity dynamic fn compat, erase marker in mono keys, abort message for Never wrapper
- **check**: Roll back stream consumption when a speculative argument check is discarded
- **check**: Roll back index narrowings, type-var bindings, span records and captures of a discarded attempt
- **codegen**: Give every function a fallback DILocation under --debug
- **codegen**: Harden --debug location handling around helper functions
- **lower**: Free a var cell created in a branch block at the end of that block
- **lower**: Skip block-end FreeCell in functions with a self tail call; correct the cell-ownership comment; add escaping-closure adversarial program
- **ir**: Keep a packed record's repr when it joins a nullable-record phi
- **ir**: Split packed/nullable record edges symmetrically, incl. Copy/Bind; only seed unseeded classes
- **ir**: Decide packed/nullable record edge splits after seeding; only type-seed all-carry classes
- **ir**: A null constant does not block type-seeding a split record phi
- **ir**: Split a packed/nullable record edge only when both sides are confirmed after seeding
- Narrow String to a string/integer literal type on `is`, and test literals by value
- Check literals in if/match branches and callback bodies against a mixed literal union
- Strip every shared concrete member when binding a generic `T | X` parameter
- Parenthesise union and function types inside `[]` and unions in diagnostics
- Take a reference to the string when boxing a narrowed literal-union read
- Free the box of a narrowed Int32 literal-union read
- Keep the place type when an integer literal type cannot narrow it in a match arm
- Point inline array-type diagnostics at the type, not its operator
- Union-receiver string read of a nullable record is a raw nullable struct (#384, #377)
- Chained read off a union-receiver nullable record; update repr unit tests; extend regression test
- One shared predicate for the union nullable-record read across codegen, repr and lowering (#393 review)
- SortBy orders boolean and array keys, rejects object keys
- SortBy key check accepts T | Error, exact numeric ordering
- **check**: Bind each generic overload's own type-parameter ids
- Invert review follow-ups
- Harden lin update rollback and dev-build detection
- **vscode**: Run tests through the test service so Rerun Last Run works
- **vscode**: Keep on-demand test items and harden rerun
- **lsp**: Skip declarations with empty names in documentSymbol
- **lsp**: Filter blank completions on all paths
- Union-receiver read with a literal-union key is a fresh +1 box, no leak (#395)
- Int-map union arm retains a plain heap result so every union-receiver arm returns +1 (#398 review)
- **runtime**: Deep-copy worker replies and release worker/withLock temporaries
- **runtime**: Address #402 review: streams, fault boundary, withLock order, aliased reply
- **runtime**: Address second #402 review
- **runtime**: Transactional thread transfer; closure-free stream adapters inherit transferability
- **runtime**: Conservative stream transferability, withLock fault guard, inline async fallback
- **codegen**: Free the unboxed box shell for get/withLock results
- **codegen**: Release the whole box for object get/withLock results; route nullable sums through finish_owned_box_result
- **codegen**: Box sum-typed values passed to shared/set/request/message and project their results
- **codegen**: Free borrowed arg box shells, box raw nullable records, release stream-intrinsic boxes, null-guard sum projection
- **codegen**: Sum projection fails with a type error when no variant matches (#410)
- **codegen**: Release local Shared handles at scope exit (#409)
- **codegen**: Release the owned node when a boxed-ABI wrapper boxes an S | Null return (#407)
- **ci**: Fix double release in the #402 stream unit test; re-bank shared_lock IR snapshot
- **runtime**: Refcount thread-pool handles; the last release shuts the pool down (#415)
- **runtime**: Pool last release never blocks (detach workers); array TAG_HANDLE release; deadlock tests
- **lsp**: Dot-completion with multi-line receivers
- **lsp**: Bound unclosed strings and cursor lookahead in lexical scan
- **codegen**: Release, not shell-free, a plain SumNode temp after CloneBox (#426)
- **codegen**: Validate AnyVal-to-sum narrowing: tag-check scalar payloads, reject foreign SumNodes, clear fault messages (#412)
- **codegen**: Consume sum projector fields one at a time, accept integer boxes for Float fields, tag-check heap fields (#412 review)
- **codegen**: Harden SumNode shell-free (fresh coerce only), guard inline reduce elem alias, model in rc_exact (#426)
- **runtime**: Give each worker a private deep copy of its handler's captured state (#403)
- **runtime**: Worker env copy shares streams, checks nested closures, derives cell kinds from one predicate (#403 review)
- **runtime**: Share a thunk's captured stream with a retain instead of stealing it; failed env copies release only what they retained (#403 review round 2)
- **rc_exact**: Model a moved Stream closure capture as consumed (#427)
- **runtime**: Refcount worker handles; last release closes (no join) and frees the handle; make close race-free (#420)
- **runtime**: Workers retain no parent closures; queued messages release themselves; weaken the shutdown-at-exit docs (#434 review)
- **codegen**: Range-check AnyVal->sum integer payloads; key sum descriptors structurally (#429)
- **runtime**: A boxed function owns its closure: lin_tagged_release releases it; partial-application env no longer keeps a separate closure slot (#422)
- **codegen**: Frozen(closure) frees its transient box shell-only and returns an independent owner; leak test skips per case (#442 review)
- **codegen**: Inline sumproj integer range check, check IntLit fields, reuse decode num_as_i128 (#440)
- **codegen**: Inline IntLit and TAG_INT32 range checks; tests for slow path agreement (#440)
- **lower**: Boxing a read of a named binding into a union drops only the read's registration, not the binding's own release (#437)
- **codegen**: Unbox a union narrowed to Iterator as its payload pointer; Iterator is a borrowing box (shell-only free)
- **match**: `is R` on a sum-node union boxes the scrutinee for the schema walk; a null AnyVal field satisfies a required AnyVal field (#455)
- **match**: #458 review - declared-field null check, decode_object agrees with is, one box per match, http uses byte lookup
- **stdlib**: Type the boxed-union FFI returns; fix process.loadAverage
- **stdlib**: Flat Float64[] load average in the runtime; i32 rm flag; tighter shape tests
- **repr**: A nullable sum read at Null is a raw null pointer (NullableSumNode), not a boxed Null (#470)
- **lower**: Widen a produced Null into a nullable sum/record slot explicitly (#470 review)
- **entries**: Free the lin_map_raw_key_at/value_at box shells after the pair takes their payloads (#460)
- Repair merge of integration.rs test appends
- **ir**: Only treat a guarded scalar-other shell free as plain for Boxed reprs; test entries on AnyVal maps
- **stdlib**: Runtime test for is Worker/ThreadPool; opaque review fixes (#465)
- **check**: Reject a function literal bound to an AnyVal annotation (#468, #473)
- **check**: Also reject a function widening to AnyVal in a literal field or call argument (#473)
- **check**: Move the function-to-AnyVal rule into compat (deep), drop site checks (#473)
- **rc_exact**: A packed sealed record read through a runtime key is a fresh +1 Index result (#459)
- **rc**: #462 review - gate the sealed runtime-key read on the repr in rc_insert/rc_exact, route lowerer and redundant-read through index_result_fresh, release the non-union sealed dynamic-key clone
- **lower**: Release the boxed object a sum-typed literal with a spread is projected from on return (#453)
- **lower**: #464 review - release a spread sum literal only when the body is provably a boxed MakeObject; ASan leak + aliasing tests
- **runtime**: Keep the literal-string intern map reachable so interned names are not leaks (#484)
- **runtime**: Own interned literals in a process-wide table so exited worker threads do not leak them
- **check**: Register cache-loaded opaque type ids for diagnostic display (#466)
- **stdlib**: Type parallel and std/event; keep the stdlib-observer AnyVal exemption; adjust tests and ir snapshots (#477)
- **check**: Restrict the stdlib AnyVal function exemption to a named observer allowlist; decide Parallel unbox from the static type (#477 review)
- **ir**: Instantiate a generic function named as a call argument at the use site; isError/isOk/isNull generic
- **stdlib**: Keep isError/isOk/isNull as (AnyVal); correct ADR-134; generic-body filter(isError) test
- **mono**: Share the generic-binding rules with the checker, thread the type env, widen within one argument (#476)
- **mono**: Coerce an instantiated generic-by-name wrapper to the expected return type; add example (#475 review)
- **mono**: Rebind union-leftover bindings, per-module lenient flag, dedupe re-checked literal diagnostics (#476 re-review)
- **lower**: Release the raw sealed-record literal of a match arm coerced into a boxed union (#472)
- **check**: Sound bare `is Worker` narrowing, report uninferred worker handles at the call (ADR-137)
- **check**: Only report a worker handle whose callee parameters no argument binds
- **check**: Reject a bare `is Worker` on a value of type-parameter type
- **check**: Bind a bare AnyVal to generic tuple/function params in a last, non-overriding pass; tests; comment cleanup
- **lower**: X is R shares the match-arm runtime test, so it agrees over raw sum variants (#488)
- **fmt**: Keep the parentheses around a binary/is/has operand of a prefix ! or ~
- **lower,fmt**: Address #491 review
- **runtime**: Free the element box shell when parsing JSON arrays (#500)
- **stdlib**: Optional HttpOptions fields, typed FFI returns for matchPath/environ
- **ir**: Gate rc_insert's fresh-projection conversions on the source repr codegen dispatches on
- **codegen**: Re-project a narrower packed record into a self-recursive alias slot (#481)
- **codegen**: Re-project nested narrower records in record fields and own the field-read projection (#481)
- **codegen,lower**: Re-project a reordered nullable record merged through if/match (#490)
- **runtime**: Keep test named descriptors alive for the pointer-keyed literal intern table
- **lower,codegen**: Re-project a reordered nullable record passed as an argument or stored into a recursive slot (#495)
- **runtime**: Free the cloned box shell in stream window_array_from
- **runtime**: Send fetchWith options.headers (#497)
- **runtime**: Reject reserved/duplicate headers, non-token methods and non-ASCII header values in fetchWith
- **check**: An open record type cannot fill a missing optional field (ADR-138)
- **check**: Literal exactness is an explicit parameter; spreads, rest and AnyVal are not exact (#505 review)
- **check**: An empty named record is not exact; AnyVal->record and open-record hints (#505 review)
- **lower**: Non-record match arms over a raw sum never match and are not lowered (#493)
- **runtime**: Release the response headers map after storing it (#510)
- **codegen**: Cycle-safe, loop-along-tail deep reprojection of recursive records (#501)
- AnyVal into a concrete slot is a checked unbox; unwrapOr is <T, D>(T | Error | Null, D): T | D (ADR-142, ADR-143, #536)
- **stdlib**: Address #522 review for runtime-built sealed records
- **rc**: Three leak and ownership fixes in pattern, if-merge and field-set lowering
- **ir**: A borrowed read is not kept as a view across a write or a call that may change its container (#519)
- **ir**: Opaque takes parameters since #489
- **ir**: Keep a retained view's pair across a call that may change its container (#519)
- LIN_SANITIZE=address fails instead of silently linking the normal runtime
- Keep an explicit LIN_RUNTIME_LIB winning under LIN_SANITIZE=address
- **ir**: Resolve Named | Null against nullable records in the conversion table
- **ir**: Repr seeds the named nullable-record form with its resolved layout; conv falls through when unresolvable (#511)
- **runtime**: Free compiled regex patterns; Regex is a refcounted handle (#518)
- **ir**: Take audited runtime symbols, packed pushes and union module slots
- **ir**: Take nullable record / sum boxes, partial applications and box_sumnode
- **ir**: Keep a flat/boxed clone as a representation change; fold in the #531/#533 review nits
- **ir**: Keep flat and boxed reads apart in redundant_read; guard rc_elide's clone elision
- **ir**: A boxed-to-flat clone is a borrowed read; intrinsics run only callables they are handed
- **check**: AnyVal parts of a literal, AnyVal-returning function values and closure returns are checked; a record pushed into an AnyVal array keeps its type
- **check**: Keep function-value covariance (rejecting it breaks AnyVal handlers); list it as a #552 gap
- Project a boxed value stored into a recursive record's Named | Null field
- Unroll recursive record fields bound by destructuring/match patterns; own array-pattern element reads
- Unroll recursive Named|Null fields bound by parameter and lambda destructuring (#549 review)
- **ir**: Fresh int-literal field boxes and boxed nullable-record string reads are owned
- **ir**: A loop phi that carries itself keeps its count in the exact verifier
- **ir**: Take object rest, union stores into dynamic containers and the generic max/min merge in rc_insert
- **check**: Limit the AnyVal-container record binding to std/array push; flat-safe lin_array_push; check computed-key map values
- **ir**: A stack-record carry class with a member some other instruction defined escapes (#561)
- **ir,codegen**: A borrowed int-key read of a map through a union box is not cloned twice, and its container is the read's parent in the insertion pass
- **ir**: A null tail-call argument into a managed parameter slot is an immortal class, not slot coupling
- **ir**: A fresh int-literal field box and a fresh nullable-record read are owned in the union model; the exact model keeps an unboxed box tracked
- **codegen**: A boxed nullable-record temp is released as a tagged box, not by its type
- Release the box a field destructured or matched out of an AnyVal/union value reads (#554)
- Record-array allocation unwinds out of async on a bad capacity and checks the data allocation
- Report a negative record-array length as such and null-check array header allocations
- SortBy key compare faults on unorderable/out-of-range input; minBy/maxBy evaluate each key once
- Keep frozen graph roots reachable so LeakSanitizer does not report them
- Register frozen roots only in the ASan runtime, including raw sum nodes
- Release the boxed sealed-record argument after shared()/set()
- Reuse box_value_yields_fresh_owned; split sealed-record leak tests and cover worker/stream
- Gate sealed-record box release on a packed-struct repr; exercise Stream intersperse and generic paths
- **runtime**: Copy the set value before any grow or mixed conversion
- **runtime**: Retain the new map value before releasing the old on overwrite
- Keep self tail-call loops and anon-layout bodies correct under callback devirt
- Resolve the self-call slot of imported generics for the callback forwarding guard
- Specialise generic siblings referenced from re-homed imported generic bodies
- Keep stdlib and replaced siblings on the boxed call when re-homing
- Reuse the importer's generic slot for re-homed siblings, skip overloads, stop polymorphic-recursion specialisation
- Detect polymorphic recursion across the spec chain by type depth, ignoring union widening
- **runtime**: TAG_SUMNODE in key/keys/type-name/server/http/retry consumers, keep-packed child reads, per-field tables, int-literal slot size
- **runtime**: Rebuild-based fallback for sum element writes, keep-packed sum fields in records, refuse writes to frozen values
- Empty array literal adopts declared flat element type on return
- Contextually typed lambdas adopt the expected flat array element for [] bodies
- Release the boxed argument after hash() and toJson()
- Box toJson's raw nullable-record and sum arguments; cover toJson and nullable/sum hash under ASan
- Give each lin test process its own binary names so concurrent runs do not collide
- Keep each lin test run's binaries in its own flock-guarded directory
- Import exported closure vals through their __val wrapper
- Initialise imported vals once through one module global
- Make imported val globals immortal, fault on re-entrant init, seed cycle value exports
- Poison a once-guarded definition whose initialiser faults in an async boundary
- Poison via one shared catch helper, close closure captures, fold imported literal vals, classify value cycles
- Immortalise closures held in imported aggregate vals; register generated __valref wrappers exactly
- Make fault-reachable runtime functions extern C-unwind so async faults become Errors
- C-unwind for macro-generated flat accessors and fn-pointer callbacks; extend guard
- Keep the CSV intern table's immortal strings reachable in the ASan runtime
- **runtime**: Declare fault-reachable sum-node, sort-key and async entry points extern C-unwind
- Fault instead of segfault when null slots are projected into a record array
- Reject non-record elements and release partial output when converting AnyVal[] to a record array
- A sum-typed variant field adopts the child node's reference, converting other layouts first
- Unroll array-pattern elements, bind nullable-sum pattern children raw, null-propagate nullable-record destructures (#563, #567, #573)
- Only object patterns require an object when no field is required (#571)
- Correct the sum-array hash test's expected value and run it without ASan too
- **check**: Match a self-recursive record row by layout in the sealed-array gate
- **codegen**: Discard a sum value coerced to Null without materializing it
- Share the sealed-array packing gate with the boxed-fallback routing; arrayAllocate over a sealed record has n slots
- **ir**: PR #615 review blockers: sum destructure, nullable-sum rest arm, AnyVal int-key nullable-record repr, has {} over sum nodes
- **ir**: Rc_insert takes the stream outcomes and unions handed to audited runtime symbols
- **ir,codegen**: A boxed nullable-record element read is a fresh projection when narrowed, projected when stored to a raw slot, and its shell is freed in an array literal (#578, #613)
- **ir**: A borrowed __valref wrapper's return is a borrow in rc_insert; the last untaken classes are taken
- **ir**: The strict RC verifier does not count a clone into a flat nullable scalar as an owner
- **codegen**: Skip the ADR-143 check on boxed temps of a known static type; re-bank IR snapshots
- Compare SwissTable int maps against dense maps by real representation in lin_map_eq
- Guard lin_sort_perm against panics and oversized arrays; total-order and stability tests
- Access the LinString hash word only through a relaxed atomic view via a raw pointer
- Restore the cached-hash fast path and keep the atomic view private
- Project recursive-record Named elements and Named|Null type args at the boundary (#566 #569 #612)
- Read recursive-record array elements through the elem_tag dispatch; gate boxed destructure on the value type (#705 review)
- Unroll a bare Named recursive-record element in match array patterns too; cover it in the destructure test
- **check**: Reject field writes through a sum-typed value (#697)
- From_tagged_records is fault-reachable, use C-unwind
- Partial-application wrappers box a direct-ABI return through the shared helper and release the callee's reference
- SortBy passes lin_sort_perm the raw key array (no union box to leak under exact RC)
- Project a wider record into a typed map's value layout at the store
- Typed equality requires an identical layout on both operands, jumps to entry for the tail self-child, keys generated functions on the layout
- Pushing a raw sum node into a sum array consumes the caller's reference when the ownership pass took its class
- Round-4 review of #529: if-else-null literal conversion, structural Error cancel in unwrapOr, call-free checked-unbox fast path
- **ir**: Keep the lowerer's RC for classes rc_insert leaves untaken, and report them (#708)
- **codegen**: Check a dynamic array key before reading it as an index; bank snapshots
- Round-6 review of #529: a converted if/match branch does not retype the whole expression; literal-message Error subtypes cancel
- Key generated drops by sum layout, read child size from header, guard on descriptor, helper debug locations
- Guard heap-free at-zero frees on the header descriptor, layout-hash sum drop names, nounwind drop helpers
- Carry drop depth across record and sum hops, iterative path at the bound, explicit sum-node kinds, shared MAX_DROP_DEPTH
- Carry drop depth across record and sum kinds in the runtime walks, one mixed iterative stack, typed child drops in sum drop functions
- Distinct sum-descriptor kind for map fields so drop, freeze and transfer treat them as maps
- Stable layout hash for drop symbol names, route unknown sum kinds to the runtime walk, conservative effect attributes on drop entry points
- Adapt drop-depth walks and sum descriptor to master's sum field tables
- Continue drop depth in generated fallbacks, inline sum release in push_dyn, stable summat/sumproj names, count note for generated drops
- **ir**: An anon-layout specialisation returns the declared open record type (#507)
- **ir**: Keep anon-layout specialisation results packed and release open-record reads (#507, #516)
- **ir**: Keep anon-layout specialisation types honest; re-specialise re-homed siblings; per-param layouts (#507, #516, #560)
- **codegen**: Materialise packed children converted into open slots and arrays so nested writes stick (#507)
- **check**: An if/match/block argument with AnyVal literal parts is checked against the parameter
- Reject replace of an overloaded export; overflow tests; sort fast path shares sort_num; docs
- Array-like union receivers share the nullable-record element read (#713)
- A generic identity call over a param keeps the packed layout in anon specs
- A recursive record's tagged array field converts in place at a packed boundary
- Replace of an overloaded export mocks every overload
- Address review of #734: window rule wording, drop dead alloc decls, no willreturn on lin_obj_alloc, stronger alloc tests
- A generic specialised across modules calls the exact overload of a sibling
- Re-homed overload members select generic and anon-record bodies by exact symbol
- Seal closures held in a frozen graph so threads sharing it never free them
- Keep sealed frozen closures reachable for the leak detector
- Freeze a closure over a private copy of its captures, guard immortal closure release, reject frozen var captures
- Frozen graph sealing can fault, so its entry points unwind
- An overloaded call with a type-parameter argument binds the generic member, not a concrete one
- Overload selection treats any argument mentioning a type parameter as generic; refresh stale alloc comments
- Kept generic originals specialise calls to generic siblings at concrete types
- Template call specialisation requires the whole argument subtree to be free of type parameters; move test to generics topic
- Free the box shell of an unsealed object sent to a worker
- Static closure cache keyed on descriptor, immortal clone only for env-less closures, bounds-safe repr update in unbox_closure_ret
- Treat an env as inline only when env_size is 0; key static closures on the descriptor name; add six-capture clone test
- Read a field shared by sum variants at different offsets or types through the node tag
- Build shared sum field reads from the result type, box all arms, and cover escapes
- Restore sums test closing brace after rebase
- Release the tagged copy built when stringifying a flat scalar array
- **test**: Stamp the ASan runtime and make every sanitizer-runtime call site rebuild a stale archive (#763)
- Release the element box tagged_to_json takes from an array
- Main-module generic originals kept after the fixpoint specialise calls to generic siblings at concrete types (#758)
- Stop leaking the sealed record projected from an AnyVal into a sum variant field
- Take the sum field's projection ownership from the code that emits it
- Fused read-modify-write declines MIXED maps and alias writes, checks where the object was loaded
- Narrow get-set fusion to one read and one write with nothing else touching the map
- Kept generic originals specialise nested concrete call chains bottom-up (#778)
- Template call specialisation rewrites each concrete-typed call node once, children first
- **ir**: Exact verifier models union closure captures; materialised Scalar|Null clones stay flat; docs for the lowerer RC deletion
- **ir**: Rc_insert models the shapes the integration tests left to the lowerer
- **ir**: Returns_alias follows phis and same-pointer clones of a forwarded result; drop dead lowerer statements
- **ir**: A boxed value projected into a raw Named | Null record is fresh
- **ir**: An element store of a boxed union into a record borrows it, as a map store does
- **compile**: An untaken ownership class is a compile error of its file, not a panic
- An un-narrowed read of a tagged sum field returns an owned copy
- AnyVal exclusion recurses into structured field types; gate shared-name check on the kill switch; real slot-align helper; packed recursive test
- The sum projector stores a tagged field's boxed copy as a box, not as the slot type
- An un-narrowed string-key read of a sum node is a fresh box in the exact RC model
- Zero a sum node's tagged slots on construction (lin_obj_alloc does not zero); LIN_POISON_BYTE debug fill and test
- Exclude the immortal small-int string cache from leak counts
- Move #738's sum field-read clone into rc_insert
- Drop the lowerer's CloneBox for un-narrowed tagged sum reads; rc_insert owns the copy
- Fuse only std/iter's range; compute the map input length once; drop the capacity clamp
- Stop leaking the sealed record projected from an AnyVal into a sum variant field
- Take the sum field's projection ownership from the code that emits it
- Project an AnyVal into a sealed-array sum variant field and release the projection
- Index-assign into an array-or-int-map union dispatches on the receiver's runtime tag
- Union-key array-or-map dispatch, nullable scalar into an int map, heap-write leak test
- Fuse only when every union member is an eligible map; align the fallback buffers; test the declined slot
- Record literal moves skip earlier duplicate keys, exclude non-pointer slots, and assert a moved operand has a value
- Release frame-owned values when a runtime fault unwinds to an async boundary
- Keep cleanup blocks last, count invokes in the IR snapshot gate, document unwind cleanup
- Gate unwind cleanup on real thread-spawning calls and close the review findings
- A fresh-record function whose literals coexist keeps the heap path; a destination shell is owned for unwind cleanup
- The exact model treats destination-passing literals and releases like their heap counterparts
- A sum node stored into a map stays owned by the caller
- Sum variant hints on a var do not carry into function bodies; tidy narrowing code
- Treat a sum read out of a boxed-map record as a fresh node
- Deterministic sum root tiebreak; update the sub-union gate comment
- Gate unwind cleanup on reachable spawns, widen the nounwind list
- A local narrowed to one variant of a nullable-children sum passes to a sum parameter as the same node
- A map narrowed out of a nullable box is always a +1 reference
- The conversion table says a map unbox is fresh; correct the predicate's comment
- Release the value of a keyed store into a non-object AnyVal
- An async thunk cannot reach a module-level var through a nested lambda
- Release the boxed scalar operand of a dynamic operation when a fault unwinds
- Fresh-record liveness keeps every defined member alive to the exits it reaches, so the post-RC re-check cannot disagree
- A destination-passing fact the post-RC IR does not bear out rebuilds the program on the heap path instead of failing
- Make worker leak-count tests independent of thread timing
- Model the sum-node to unpackable-record narrowing as a fresh materialisation (#809)
- Publish lin test run directories only once locked
- Sweep abandoned staging directories of killed lin test runs
- Track scalar boxes in the exact model so unwind cleanup covers every live one
- Test returned and stored scalar boxes
- A sum value stored into an integer-keyed map is materialised like a string-keyed store
- Keep Error literals packed and out of sum unions; narrow thread-global rule; adapt tests to ADR-144
- Self-call lowering carries no lowerer RC after stage 9; re-bank snapshots
- Canonicalise only the exact one-level expansion of a registered sum
- Dead_union_result removes only unused union Phis of boxed scalars, keeps debug-declared values, is called at both pipeline sites
- Atomic refcounts for values reachable from module globals, in a runtime flavour linked only into thread-spawning programs
- Restore master's versions of eight files an earlier squash of this branch had reverted
- Promote a record pushed with lin_sealed_ptr_array_push_owned into a shared array; move the entry-module acceptance tests to imported modules (ADR-144)
- Restore master's micro_sum_subunion_param benchmark and the sum_canon drop-function canonicalisation an earlier squash dropped
- Build the shared-refcount runtime in benchmark and dev scripts
- Release the cells a frame still owns when a fault unwinds through it
- **rc_exact**: Exact-verifier model gaps (#742 #743 #764 #766 #767 #626): scalar-slot stores, array element ownership, sum constructor operands, tagged sum field reads, phi liveness
- **check**: Verify generic instantiations against concrete params (#508)
- **ir**: A truthiness coerce of a managed value is a borrow in rc_insert; re-record stale xmod gate rows against current master
- Bounds elision assumes nothing about the parameters of a function whose value escapes
- Only an escaping closure poisons bounds facts, not a top-level function's own slot closure
- **ir**: Rc_insert treats a truthiness coerce of a managed value as a borrow
- **check**: Reject non-Boolean operands of && and ||
- Normalise the numeric tag when a boxed integer is read as a Float64 or other-width pair
- Convert a boxed argument to a pair slot at a self tail call
- **runtime**: Define the flat Float32/Float64 array equality the codegen calls
- Instantiate a generic function used as a value at the context's function type; make check agree with build for uninferable generic uses
- Instantiate generic function values in return, assignment and nullable-function positions; drop the B3 check-time rejection
- A sum node assigned into an AnyVal or union array element is boxed
- Keep a borrowed read of a module var alive across a loop that reassigns it (#836)
- **codegen**: Compare tuples element by element
- **check**: Check a later literal argument against the type parameter an earlier one bound
- **check**: A function literal bound to a union-typed val is a value of the union, not a function slot (#846)
- **runtime**: Read shared refcount words atomically before choosing the plain or CAS path (#856)
- **check**: Join a Number var with a numeric literal as the var so the instantiated family survives (#840)
- **mono**: A Number branch join takes the concrete program's join type (regression from #857)
- **check**: A Number var joined with a numeric literal is a derived type variable that resolves per instantiation like the concrete join
- **check**: Confine derived type variable ids to a decodable range
- **check**: A derived variable whose source is bound to another generic variable derives from that variable
- **check**: Encode derived type variables inside the source variable's module id range
- **check**: Derived variable offsets count from the module range's first id
- **mono**: An if over numeric arms takes the concrete join of the widened arms
- **mono**: Re-derive numeric array element and closure return types after substitution widened them
- **check**: Verifier tolerates literal-joined numeric unions and widened returns; re-record the generic gate; drop KNOWN_FAILING
- **mono**: Drop the array element re-derive
- **mono**: Drop the if-arm re-join; arithmetic in an arm keeps narrowing through the phi as before
- **check**: The instantiation verifier skips a recursive call's operand and float-widened array elements it cannot model (#861)
- **runtime**: Define the flat Float32/Float64 array equality the codegen calls
- **codegen**: Compare tuples element by element
- **lsp**: Recognise the expanded Asserter<T> receiver for std/test matcher completion
- **verify**: Model the shapes #729's verifier skipped: narrowing of an instantiated wide value is diagnosed, undeclared numeric array returns follow the body
- **verify**: Only an if/match join counts as the type variable's own wide value
- **check**: Async flattens a nested promise in its type, so await yields the inner value
- **mono**: Closures escaping an anon-record specialisation through a var or a returned closure keep the argument layout (#728)
- **check**: A lambda returning the enclosing generic's rigid type parameter binds the combinator's result variable to it (#541)
- **lower**: Sum values bound by array patterns, boxed-scrutinee sum children and val destructuring ...rest over a sum (#709)
- **mono**: A reassigned var's closures are frozen with its initial value (#728)
- **lower**: A recursive record array assigned to a same-shape alias is converted, not copied (#701)
- **install**: Treat liblin_runtime_shared.a as optional so master's install.sh works with v1.3.0

### Documentation

- Renumber promise-ownership ADR to ADR-103 (ADR-102 taken by #229)
- Perf re-audit of cd9182bd..b0cc138f (PERFORMANCE.md 5.24)
- ADR-117 review fixes
- ADR-122 record-slot classifier, stage 7 items examined
- ADR-123
- Clarify sort vs sortBy
- Correct sortBy mixed-type and NaN key notes
- Literal-type narrowing, array fromJson targets, generic union inference (ADR-127..129)
- ADR-031 names only the fromJson targets that still need an alias
- ADR-127 records when the literal callback check runs
- **event**: A reducer closing over a var fails emitter creation; test (#420)
- A caught async fault leaks everything the unwound frames own (#439)
- **runtime**: Scalar reply fast path relies on the owned-box convention; cached boxes cross as the same pointer
- A record stored in an anonymous generic record is a copy (ADR-131, #372)
- **lower**: Entries inline header - FreeBoxShell the raw key/value boxes
- Regenerate stdlib reference pages
- **adr**: ADR-126 stage 10c coverage and NO_LOWERER_RC numbers
- **adr**: ADR-126 stage 10d: not single-def and union view
- **adr**: ADR-126 stage 10d NO_LOWERER_RC count after the master merge
- Move ADR-138 to the end of DECISIONS.md
- **adr**: ADR-126 stage 10e; bank the micro_fromjson_map snapshot drop
- Renumber the deep-reprojection ADR to ADR-140 (ADR-139 is taken by #522)
- ADR-143 notes the match-arm skip
- Link the ADR-143 follow-up issue #552
- Regenerate std/regex page
- ADR-126 #519 cost numbers
- ADR-139 covers the http/url/net/process record returns
- **known-issues**: List the function-value and closure-container gaps under #552
- Regenerate stdlib docs-site for string.lin comment changes
- Update compare README for the deepened workload sizes
- Document multifile_hotloop and benchmark sizing
- Register and document the new compare workloads
- Typed structural equality (NaN and identity rules, measurements)
- Record final allocation counts for typed equality
- Generated drop functions
- Regenerate stdlib docs for the sum/product overloads
- INITIAL_CAP is 8; the string hash is the word-at-a-time fold
- Gate class count after the integration-test models
- ADR-126 addendum notes the NamedNullableBox row and the via_call phi rule
- Record the fused is-Error test and narrow-rebox cancellation measurements
- The object test is no longer branchless
- ADR-144, Error literal tag, thread-global rule
- Correct the generic gate's shape count in ADR-141
- Exact-verifier shared predicates note ASan as the backstop; parse LIN_RC_INSERT_CLASSES as the pass does; CellSet ty is the slot type; doc comments attach to their own functions (#834 review nits)
- Regenerate docs-site/content/stdlib

### Features

- Module-qualified declaration identity (DeclId) replaces bare type names
- Exact ownership verifier (LIN_VERIFY_RC=exact) and the leaks it found (simplification stage 6c)
- Total sealing, records alias through dynamic slots, containers are invariant (simplification stage 7, step 1)
- Anonymous and un-annotated record types are packed structs (stage 7 step 2, decision 2)
- Accept an array type as the fromJson target (`StopId[].fromJson(v)`)
- Add invert to std/object
- Add lin update and lin version commands
- **stdlib**: Nominal opaque handle types (type Name = opaque) for Worker, ThreadPool, Emitter
- **check**: Parameterised opaque handle types, Worker<Msg, Reply> and Emitter<T, S> (ADR-137)
- **stdlib**: Type the AnyVal sites in iter/test/regex
- **stdlib**: Bind a bare AnyVal argument to generic tuple/function params; drop AnyVal sort/map copies in std/array
- **stdlib**: Type unwrapOr as <T>(T | Error | Null, T): T; skip dropped generic originals in the first-class scan (ADR-142)
- **rc**: Rc_insert takes Null crossings, boxed Named-to-record projections and nullable-sum / sum-node projections from the conversion table
- **rc**: Rc_insert and rc_exact count the raw Named | Null record form, and agree on boxed Named-to-record projections
- **ir**: Rc_insert takes the sum-to-sealed-variant projection and named closures
- **ir**: Rc_insert takes the nullable-sum narrowing and the minBy/maxBy element box
- **ir**: The lowerer's hand-placed RC is dropped after rc_insert by default (LIN_LOWERER_RC=1 keeps it)
- Field writes on a sum-typed place narrowed to one variant (#699)
- LIN_NO_AVX512 builds a valgrind-decodable optimised binary
- **stdlib**: IsError/isOk/isNull are generic <T>(x: T): Boolean
- **stdlib**: Type expect/toBe/toSatisfy by the value under test; sweep async.test.lin; docs

### Other

- Merge pull request #161 from Lin-Language/fix/nullable-sum-param-leak

fix: nullable-sum param leak + fromJson narrowing (#159)
- Merge pull request #169 from Lin-Language/ci/cancel-superseded-runs

ci: cancel superseded CI, Docs and rolling-release runs
- Merge pull request #164 from Lin-Language/fix/tail-call-arg-leak

fix: 40-byte leak per tail call with projected/sealed arg (#158)
- Merge origin/master
- Merge pull request #162 from Lin-Language/perf/nullable-sumnode-layout

perf: represent `S | Null` sums as a raw nullable *SumNode (#87 stage 1)
- Merge pull request #168 from Lin-Language/ci/asan-generated-code

ci: LIN_SANITIZE=address - ASan-instrument generated code, use in CI
- Origin/master into fix/asan-findings (keep #165 Named-slot rule + #162 nullable-sum rule; drop fixed CI skips)
- Merge pull request #171 from Lin-Language/fix/asan-findings

fix: three ASan findings (#165, #166, #167)
- Merge pull request #193 from Lin-Language/perf/audit-2026-12-02

perf: 2026-12-02 audit; restore CSE of scalar-nullable map reads (cse_field_reads +70%)
- Merge remote-tracking branch 'origin/master' into fix/leaks-reduce-tree-closure
- Merge pull request #199 from Lin-Language/fix/leaks-reduce-tree-closure

fix: leaks in reduce heap seeds, recursive-record array index, local closures
- Origin/master into fix/crash-cluster
- Merge pull request #203 from Lin-Language/fix/crash-cluster

fix: crash cluster (#194 #182 #183 #177 #181)
- Merge origin/master into perf/nullable-sum-child-slots

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/master' into perf/nullable-sum-child-slots
- Merge origin/master into perf/nullable-sum-child-slots

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #198 from Lin-Language/perf/nullable-sum-child-slots

perf: nullable sum children as inline *SumNode slots (#87 stage 2)
- Origin/master into fix/numeric-repr-cluster
- Merge pull request #205 from Lin-Language/fix/numeric-repr-cluster

fix: numeric representation cluster (#174 #176 #190)
- Merge remote-tracking branch 'origin/master' into fix/checker-cluster

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into fix/nullable-record-boundaries
- Merge origin/master into fix/nullable-record-boundaries

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #210 from Lin-Language/fix/record-nullable-field-and-is-float

fix: unsealable recursive record self-field (#208), is <Record> exact numeric tags (#207)
- Origin/master into fix/nullable-record-boundaries
- Merge pull request #200 from Lin-Language/fix/nullable-record-boundaries

fix: nullable sealed record (P | Null) raw-vs-boxed boundary mismatches
- Origin/master into fix/checker-cluster
- Merge pull request #209 from Lin-Language/fix/checker-cluster

fix(check): cluster of checker bugs (#175 #180 #184 #195 #196 #197)
- Merge origin/master into fix/leak-cluster-2

Resolve call.rs (keep both the sealed-arg/return releases and master's nullable-record arg/return handling); re-append regression tests on master's integration.rs; refresh stale filter comments and drop unused free_combinator_sum_elem.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #212 from Lin-Language/fix/leak-cluster-2

fix: leak cluster 2 (#201, #202, #204)
- Origin/master into fix/recursive-sub-union
- Merge pull request #215 from Lin-Language/fix/recursive-sub-union

fix: recursive sub-unions use the full sum's children (#163)
- Origin/master into perf/cluster-206-186-188 (PERFORMANCE.md §5.21 → §5.22)
- Merge pull request #217 from Lin-Language/perf/cluster-206-186-188

perf: linear sum-list build (#206), faster fromJson map values (#188)
- Origin/master into fix/crash-216-leaks-213-214
- Merge pull request #219 from Lin-Language/fix/crash-216-leaks-213-214

fix: nested sum literal crash (#216), narrowed-sum match leak (#213), papp + call_body_closure leaks (#214)
- Origin/master into fix/closure-sum-param-single-variant
- Merge pull request #221 from Lin-Language/fix/closure-sum-param-single-variant

fix: sum args through local closures; distinct local closure symbols (#218)
- Merge pull request #222 from Lin-Language/fix/reduce-sealed-acc-leak

fix: reduce with sealed-record seed leaks one struct per call (#220)
- Merge pull request #225 from Lin-Language/fix/exhaustiveness-module-names

fix(check): exhaustiveness must not equate same-named recursive types across modules (#211)
- Merge remote-tracking branch 'origin/master' into perf/nullable-sum-stage3
- Merge remote-tracking branch 'origin/master' into perf/nullable-sum-stage3
- Merge pull request #223 from Lin-Language/perf/nullable-sum-stage3

perf: unbox nullable record fields, variant self-aliases and un-narrowed reads in sums (#87 stage 3)
- Merge pull request #226 from Lin-Language/ci/macos-stability

ci: stabilise macOS test job (timeout + flaky timing test)
- Origin/master into fix/sum-record-edge-cases
- Merge pull request #227 from Lin-Language/fix/sum-record-edge-cases

fix: six sum/record edge cases (#224)
- Origin/master into fix/wrapping-div-shift
- Merge pull request #228 from Lin-Language/fix/wrapping-div-shift

fix: wrap signed MIN / -1 and mask shift amounts (#112, #178)
- Merge pull request #229 from Lin-Language/fix/invariant-mutable-containers

fix: mutable containers are invariant in numeric element type (#110)
- Origin/master into fix/refcounted-promises
- Merge pull request #231 from Lin-Language/fix/refcounted-promises

fix: refcount promises so async() stops leaking (#170)
- Merge pull request #233 from Lin-Language/fix/invariant-record-numeric-fields

fix: make record fields invariant in numeric type (ADR-104)
- Merge pull request #234 from Lin-Language/fix/shared-stream-array-and-match-error-leaks

fix: Shared/Stream array element leak and closure-call union result leak (#232)
- Merge pull request #254 from Lin-Language/fix/checker-false-rejections-r3

fix: checker false rejections (#241 #244 #235 #252 #239 #246 #248 #245)
- Origin/master into fix/crash-cluster-r3
- Merge pull request #255 from Lin-Language/fix/crash-cluster-r3

fix: crash/UAF cluster (#236 #247 #249 #251 #253)
- Origin/master into fix/leak-cluster-r3
- Merge pull request #258 from Lin-Language/fix/leak-cluster-r3

fix: leak cluster r3 (#250 #240 #242 #243 #237 #238) + dense-map OOB (#256)
- Origin/master into fix/int-keyed-map-is-and-literal-keys
- Merge pull request #259 from Lin-Language/fix/int-keyed-map-is-and-literal-keys

fix: deep-validate is on int-keyed maps; error for inline int-literal map keys (#257)
- Merge pull request #261 from Lin-Language/perf/reaudit-2026-12-03

docs: perf re-audit of the 2026-12-02/03 correctness merges
- Merge pull request #278 from Lin-Language/perf/bounded-recursive-release

perf: bounded-recursion drop of recursive children (fixes #260)
- Merge pull request #280 from Lin-Language/fix/zip-mapvalues-equality

fix: zip/mapValues over records, cross-kind equality
- Origin/master into fix/nullable-record-boundaries-r4
- Merge pull request #279 from Lin-Language/fix/nullable-record-boundaries-r4

fix: nullable-record boundary bugs (#265 #266 #267 #269 #270 #271)
- Merge remote-tracking branch 'origin/master' into fix/leak-cluster-r4

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #282 from Lin-Language/fix/checker-stdlib-r4

fix: #268 #274 #276 #277 (checker + stdlib round 4)
- Origin/master into fix/leak-cluster-r4
- Merge pull request #283 from Lin-Language/fix/leak-cluster-r4

fix: leak cluster round 4 (#262, #272, #273)
- Merge pull request #286 from Lin-Language/fix/split-empty-delimiter

fix: split("") splits into code points instead of yielding boundary empties
- Merge pull request #287 from Lin-Language/simplify/stage-0

simplify stage 0: RAPTOR in CI, delete columnar/inline arrays, has-T tests
- Merge pull request #293 from Lin-Language/simplify/stage-0b

simplify stage 0b: boundary fuzzer, leak-count oracle, IR snapshot gate
- Merge pull request #294 from Lin-Language/simplify/stage-1

simplify stage 1: one type classification (classify) replaces the class predicates
- Merge pull request #295 from Lin-Language/simplify/stage-3

simplify stage 3: module-qualified declaration identity (closes #211, #268)
- Merge pull request #297 from Lin-Language/simplify/fix-296

fix: key imports by canonical module identity, not the importer's spelling (#296)
- Wip stage 4
- Merge pull request #300 from Lin-Language/simplify/stage-4

refactor: declared-repr checker, and a closure tail-call carry bug it found (stage 4)
- Merge pull request #301 from Lin-Language/simplify/stage-5a

refactor: named conversion table in the lowerer (stage 5, step 1)
- Merge pull request #303 from Lin-Language/simplify/stage-5b

refactor: conversion table states ownership and codegen consults it (stage 5, step 2); fixes a sum re-projection leak
- Merge pull request #304 from Lin-Language/simplify/stage-5c

refactor: repr-aware conversion list drives codegen; own Fresh conversion results (fixes 4 leaks) (stage 5c)
- Merge pull request #305 from Lin-Language/simplify/stage-5d

fix: re-project a boxed branch value merging into a sum type (#302); box a sum-typed return in the boxed-ABI wrapper
- Merge pull request #306 from Lin-Language/simplify/stage-6a

Stage 6a: refcounted var cells, leaked closure captures and merges (#290)
- Merge pull request #307 from Lin-Language/simplify/stage-6b

Stage 6b: remaining #290 leaks, #292 double free, callback-parameter convention analysis
- Merge pull request #308 from Lin-Language/simplify/stage-6c

Stage 6c: exact ownership verifier (ADR-116) and the leaks it found
- Merge pull request #310 from Lin-Language/fix/288-298

fix(fmt): keep comments inside multi-line type bodies and object literals
- Merge pull request #311 from Lin-Language/fix/281-284

fix: frozen() boxed-union double owner and map R | Null callback leak (#281)
- Merge pull request #312 from Lin-Language/fix/309

fix: AnyVal to flat-array coercion ownership (#309)
- Merge origin/master into simplify/stage-7a

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- IR snapshots gain lin_named_desc_same on the projector slow path
- Merge pull request #315 from Lin-Language/fix/309-followup

fix: AnyVal unbox ownership follow-ups to #312 (#309)
- Merge pull request #316 from Lin-Language/fix/313

docs: AnyVal narrowing to a flat-array param is a converted copy (#313)
- Merge origin/master into simplify/stage-7a; renumber our ADR to 118

#316 took ADR-117. Update ADR-116's open findings (the flat-array argument leak was fixed by
#312 and #315).

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #314 from Lin-Language/simplify/stage-7a

Simplification stage 7, step 1: total sealing (tagged record slots), record identity through dynamic slots, invariant containers
- Cross-layout scalar record equality, resolve unit tests, docs
- Merge pull request #317 from Lin-Language/fix/299

fix: explicit numeric cast for mixed-width range bounds; drop declared-repr exemption (#299)
- Merge pull request #318 from Lin-Language/fix/298

fix: an entry module imported back by a dependency is compiled once (#298)
- Merge pull request #319 from Lin-Language/fix/asan-stale-runtime

ci: fix ASan job stale lin-runtime staticlib (lin_cell_alloc undefined)
- Merge origin/master into simplify/stage-7b; number our ADR 121

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- IR snapshots for packed anonymous records
- Keep sealed.rs additions out of the packer; no fmt machinery in the record-write faults
- Merge pull request #320 from Lin-Language/simplify/stage-7b

simplify: stage 7 step 2 - anonymous and un-annotated record types are packed (ADR-121)
- Layout-check robustness, reject help/version/print-* LIN_LAYOUT_FLAGS, lock LLVM option parsing (#322)
- Merge pull request #322 from Lin-Language/perf/runtime-layout-321

perf: 64-byte function alignment removes runtime-layout variance (dijkstra)
- Merge pull request #323 from Lin-Language/ci/macos-hang-guard

ci: per-step timeouts for hang attribution (#68)
- Merge remote-tracking branch 'origin/master' into simplify/stage-7c
- Merge pull request #324 from Lin-Language/simplify/stage-7c

refactor: one record-slot classifier (stage 8 step 1, ADR-122)
- One descriptor walk (sealed::for_each_slot, sumnode::for_each_variant_slot) with exhaustive slot enums
- FieldSlot::is_tagged, drop redundant parentheses
- Stage 8b: unified slot store, NKind enum, delete conv_legacy/classify_drift, tests
- Merge pull request #325 from Lin-Language/simplify/stage-8b

refactor: one descriptor walk, one slot store, delete migration twins (stage 8 steps 2-3, ADR-123)
- Stage 8c: one projection load (FieldSource, load_projected_field), ADR-124, adversarial test

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #327 from Lin-Language/simplify/stage-8c

refactor: one projection load (stage 8 step 3, ADR-124)
- Merge pull request #328 from Lin-Language/fix/ci-timeouts

ci: size the test job timeouts for the Linux runner
- Merge origin/master into fix/326-array-packable
- Merge pull request #329 from Lin-Language/fix/326-array-packable

fix #326: array-packable records with int-literal-union/sum fields; element writes never dropped
- Stage 9a: ownership insertion pass (lin_ir::rc_insert, LIN_RC_INSERT=1), ADR-126

Derives retains/releases from per-instruction def/use facts with Perceus placement (liveness, edge
splitting, views kept alive through their parent or pinned across a clobber) instead of the
lowerer's scope frames. A class is taken only when every def and use is in the tables; the pass
strips the lowerer's RC for taken classes and re-derives it. rc_elide gains the interference
rules the insertion output needs (under the flag only: IR with the flag off is byte-identical to
master). Gated behind LIN_RC_INSERT=1; CI runs the corpus through it with the exact verifier.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #331 from Lin-Language/fix/330-boxed-array-nullable-record

fix #330: nullable-record field read from a boxed array of mutually recursive records
- Merge master into stage-9a
- Merge pull request #332 from Lin-Language/simplify/stage-9a

stage 9a: ownership insertion pass (rc_insert, LIN_RC_INSERT=1), ADR-126
- Stage 9b-1: soundness fixes to the insertion pass from the #332 review

Callback intrinsics (any argument that can hold code) are clobbers; phi edge splitting decides by
terminator kind; arguments of intrinsics with unmanaged results and ObjectRest sources are not taken;
env knobs read once, bisection knobs trimmed to ONLY/SKIP/CLASSES/DUMP. A test for each.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #333 from Lin-Language/simplify/stage-9b

stage 9b-1: soundness fixes to the insertion pass (#332 review)
- Stage 9b-2: conversion classes (Unbox, projections, alias Box) from conv::convert; #333 review fixes

Fresh unbox/projection = owned result; borrowed unbox pinned; alias Box of string/array/map with only
borrowing uses keeps its payload alive until the shell is freed. rc_elide's strict interference only
for rc_inserted functions (nbody 7x regression otherwise). can_hold_code recursive; ASan e2e repro on
a taken parent. Takes 74% -> 87% of classes on examples/calc.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #334 from Lin-Language/simplify/stage-9b2

stage 9b-2: conversion classes for the insertion pass (+ #333 review fixes)
- Wip 9b-3: tail calls, union reads, clonebox strictness
- Stage 9b-3: tail calls, borrowed union reads as containers' lifetime, #334 review fixes

Self tail calls are modelled (consume + fresh, pass-through free); borrowed union reads keep their
container alive via read_parent (also read by rc_elide to decide which writes invalidate a clone
elision); map unbox follows codegen (+1 unless exactly M|Null); Instruction::Unbox not modelled;
shell-freed by alias root; ASan e2e test really links the ASan runtime, plus the captured-var case.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #335 from Lin-Language/simplify/stage-9b3

stage 9b-3: tail calls and borrowed union reads (+ #334 review fixes)
- Stage 9b-3b: #335 review fixes (exact tail-call slots, union-read whitelist, alias-root write interference, default-path clone elision across assigning calls)

- tail calls: LinFunction::tco_exact_slots; codegen back edge/exit follow the pass's protocol for taken slots
  (fixes the swap leak and the pass-through-then-replace use-after-free), param/arg class coupling,
  pass-through args rewritten to the param temp, fresh rebuilt
- union reads: bare Unbox / unmanaged alias-returning Borrow intrinsics no longer count as instant uses
- rc_elide: write interference compares alias roots; CloneBox of a mutable global/cell read is kept across
  calls that may assign it (module-wide Writes analysis, default build too)
- conv::map_narrowing_is_bare_unbox shared by codegen and the pass

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9b-3b: #336 review fixes (slot-read soundness for imports, aliases, plain rc globals/cells; unbox alias re-check)

- Writes summary: unresolved non-lin_ Named calls are writes once a writer closure exists; non-local keys use clobbers purity
- slot reads resolved through alias roots; Retain/Release pair elision uses the same may-write test (plain String globals/cells)
- rc_insert: a modelled unbox read whose result class is not taken leaves the container alone
- ASan tests for each repro; ADR addendum describes the Writes summary and its limits

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #336 from Lin-Language/simplify/stage-9b3b

stage 9b-3b: #335 review fixes (exact tail-call slots, union reads, default-path clone elision)
- Stage 9b-4a: box lifecycle audit and owner boxes in the insertion pass

- LIN_BOX_AUDIT=1: kind (alias / owner / scalar) and end-of-life categories of every Coerce box
- an alias box (string / array / map) that is not a transient borrow and never shelled owns its payload:
  the Coerce consumes the payload, so returned / phi'd / stored boxes no longer leave their payload class to the lowerer
- ADR-126 addendum with the measured lifecycle and the decision not to add box instructions

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #339 from Lin-Language/simplify/stage-9b4a

stage 9b-4a: box lifecycle audit and owner boxes in the insertion pass
- Stage 9b-4b: callee-owned returns (box_shell), positive box ownership, #339 review fixes

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9b-4b: ADR + snapshots
- Stage 9b-4b: box_shell hardening from the #341 review (repr-aware CloneBox, intrinsic allowlist, fixpoint taint, single computation)

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9b-4b: snapshots (4 benchmarks keep one guarded shell free whose shell repr is not proven boxed)

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9b-4c: runtime symbols and non-shell results resolve the guarded shell free

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Review of #340: definite-owner flag for TCO slots, Map-only fresh index read, shared IndexSet carve-out predicate

- TCO: a heuristic slot whose value arrived as a fresh argument is definitely owned and skips the entry-pointer guard
  (a fresh +1 equal to an entry pointer leaked one reference per iteration).
- Index lowering drops the retain only for a string-keyed Map receiver (the codegen Map arm).
- Tail-call pre-release: captured-var assignment results are registered twice (tracked); Map temps stay per-registration
  (shown balanced for merge and narrowing shapes under ASan).
- One predicate (index_set_source_stays_owned) for the lowering, rc_exact and rc_insert.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/tco-uaf-337-338
- Merge pull request #340 from Lin-Language/fix/tco-uaf-337-338

Fix TCO use-after-free (#337) and exact-verifier findings over RAPTOR (#338)
- Origin/master into simplify/stage-9b4b
- Merge pull request #341 from Lin-Language/simplify/stage-9b4b

stage 9b-4b: callee-owned returns made checkable, positive box ownership
- Merge remote-tracking branch 'origin/master' into simplify/stage-9b4c
- Any non-scalar, non-heap result type can be a shell (named nullable, sum, nullable forms)
- Merge pull request #342 from Lin-Language/simplify/stage-9b4c

stage 9b-4c: runtime symbols and non-shell results resolve the guarded shell free
- Wip 9c: root reads of mutable globals pin only across an assigning instruction; clone elision window ends at the last real read
- Merge branch 'simplify/stage-9b4c' into simplify/stage-9c
- Stage 9c: mutable-global reads pin only across an assigning instruction; clone elision window ends at the last real read (micro_map_rmw)

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9c: tests and ADR for the micro_map_rmw fix

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9c: clone elision keeps the conservative window for aliased clones, refuses chains; per-function block index

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #343 from Lin-Language/simplify/stage-9c

stage 9c: micro_map_rmw (mutable-global reads pin only across an assigning instruction; clone elision window)
- Stage 9d: boxed unions as classes in rc_insert; guarded frees against indirect call results resolved

Union (TaggedVal) values are first-class classes with two tokens, the 16-byte shell and the payload reference:
owned results (calls, clones, scalar and record boxes, array reads, phis), alias boxes of strings / arrays /
maps / closures / unsealed records (shell only; the payload class outlives them, a consume retains the box),
and borrowed parameters / slot reads. Whole-box consumers (return, phi, cell, closure capture, mutable global)
clone when the class does not own the box or is used afterwards; element stores take the payload only.
box_shell resolves guarded frees against indirect call results (every Lin function returns an owned union).

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Stage 9d: clone views, borrowed-read alias propagation, tests, ADR-126 addendum

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/issue-344-stale-global-read
- Merge pull request #345 from Lin-Language/fix/issue-344-stale-global-read

fix: stale reads of a mutable module var/cell across an assigning call (#344)
- Merge remote-tracking branch 'origin/master' into stage9/union-classes

# Conflicts:
#	crates/lin/tests/integration.rs
- Union classes in tail-call functions (exact slot protocol)
- Stage 9d review: indirect-call freshness is a checked whole-program fact; pass uses box_shell facts for call results

- box_shell: seed only parameters that can be a caller's TaggedVal shell; Freeze and lin_stream_repeat allocate;
  export per-function ret_may_alias and ANY_ALIAS_KEY; an indirect call's guard is resolved only when no function of
  the program (imports included) may return an alias; a release without a box type keeps its guard
- rc_insert: a call result is Owned only for a callee that cannot alias (direct / named / indirect), an audited runtime
  symbol, or a symbol whose arguments are all scalars or strings; otherwise Unknown
- tests: IR-level for each of the above, and an end-to-end ASan test of forwarding callees through direct, parameter and map calls
- Merge branch 'stage9/union-classes' into stage9/union-tailcalls
- Stage 9e: union classes in tail-call functions, union cell reads, more audited runtime symbols

- a tail argument consumes a whole box (retain an alias box, clone a parameter handed to another slot, mark fresh);
  union parameter slots are exact. Fixes a pre-existing leak (alias box passed to a union parameter) and a hang (same
  alias box in two slots) with the pass on
- CellGet of a union cell is a borrowed Stable view
- lin_array_slice_dyn/unique, lin_keys_any, lin_map_get_or_insert_array, lin_stream_cycle/repeat audited as borrowing
- tests: tail-call IR unit test, tail-call / cell / global end-to-end differential tests under ASan + leaks
- Stage 9d review: indirect-call guards resolve only in the last module; a typeless argument is not a leaf

An import is compiled before the modules that import it, so an indirect call in it can reach a closure of a later
module. resolve_guarded_shell_frees / rc_insert::run take closed_world (true only for the entry module); an import keeps
its indirect guards and treats indirect results as unknown, while its exported ANY_ALIAS fact stays honest.
args_are_leaves: a temp with no recorded type is not a leaf. Tests: unit (import keeps the guard) and a two-module ASan test.
- Merge branch 'fix346' into stage9/union-tailcalls

# Conflicts:
#	crates/lin/tests/integration.rs
- Stage 9e review: a consumed union cell read stays with the lowerer; tail-call nits

A CellGet class is a borrowed view of the cell's own box, valid until the cell is assigned or freed; a consume of it (a
return through an alias, a phi edge, a store, a capture, a tail argument) would take its clone after the scope-exit
FreeCell, so such a class is not taken. Removes the dead 'if false &&' branch, fixes the rewrites doc, stops cloning the
parameter list per rewrite. Tests: IR unit + an end-to-end differential for returned cell reads.
- Merge pull request #365 from Lin-Language/perf/align-nofallthru

perf: align non-fallthrough blocks to 64 bytes (layout stability, #321)
- Merge pull request #359 from Lin-Language/perf/string-ascii-index

perf(runtime): ASCII fast path for charAt/charCode
- Merge pull request #360 from Lin-Language/perf/string-no-pool

perf(runtime): drop the Mutex-guarded small-string freelist
- Merge pull request #361 from Lin-Language/perf/fast-mimalloc

perf(runtime): call mi_malloc/mi_zalloc directly for <=8-byte-aligned layouts
- Merge pull request #362 from Lin-Language/perf/release-fastpath

perf(runtime): leaf fast path for lin_array_release / lin_map_release
- Merge pull request #364 from Lin-Language/perf/zeroed-sealed-alloc

perf(runtime): alloc_zeroed for sealed/sumnode blocks
- Merge pull request #363 from Lin-Language/perf/inline-unbox

perf(codegen): module-local inlinable lin_get_tag / lin_unbox_* bodies
- Merge pull request #366 from Lin-Language/bughunt-fuzz

Fix interpolation diagnostics, fmt of interpolations, padStart empty pad; adversarial regression suite and extra fuzz crossings
- Merge pull request #374 from Lin-Language/followups

Review follow-ups for #366: fmt escapes, per-program adversarial tests, more programs, fuzz tables
- Merge remote-tracking branch 'origin/master' into stage9/union-tailcalls
- Nullable-record same-value joins: the merge owns the re-read, a Null-narrowed arm takes the same null-safe reference

The exact/LeakSanitizer assertions for test_nullable_record_same_value_on_both_arms_of_null_join and the parameter-form test
follow once #375 lands; they need its repr fix.
- Freeze is fresh only for a boxed union argument in a boxed representation
- Merge remote-tracking branch 'origin/stage9/union-classes' into stage9/union-tailcalls

# Conflicts:
#	crates/lin/tests/integration.rs
- Review of #358: chained read through an open-record nullable field is raw; string-key sets agree; named-nullable results excluded from nr_box_arm

- is_raw_nullable_ptr_expr: an open-object string-key Index is a raw nullable struct (#371), so w["v"]["x"] no longer registers the inner read twice
- rc_exact::string_key_ty: String, a literal or a union of literals; used by the lowering, the repr/exact gates (a literal-union key leaked)
- nr_boxed_result excludes a self-recursive Node | Null result (boxed without a retain)
- tests: chained read, literal-union key
- Merge pull request #373 from Lin-Language/fix/347-350

fix: arity check for all-AnyVal functions; NO_OPT callback wrapper over empty array
- Merge pull request #381 from Lin-Language/fix/fmt-markdown

style: re-escape control characters in docs-site markdown builder
- Merge pull request #376 from Lin-Language/fix/stream-double-consume

fix(check): single-use Stream inside toString/length argument rejected as consumed twice
- Merge remote-tracking branch 'origin/master' into fix346

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/stage9/union-classes' into stage9/union-tailcalls
- One shared key predicate for open-record reads: every non-numeric key (rc_exact::open_object_key_ty) at the lowering, the repr seed and the exact model; AnyVal-key test
- Merge pull request #358 from Lin-Language/stage9/union-tailcalls

stage 9e: union classes in tail-call functions, union cell reads, more audited runtime symbols
- Merge pull request #346 from Lin-Language/stage9/union-classes

stage 9d: boxed unions as classes in rc_insert; indirect-call guard resolution
- Merge pull request #382 from Lin-Language/fix/debug-info-inline-calls

fix(codegen): fallback DILocation per function under --debug
- Merge remote-tracking branch 'origin/master' into u358

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #385 from Lin-Language/stage9/union-classes

stage 9e: union classes in tail-call functions, union cell reads, bug-hunt RC fixes (#358)
- Merge pull request #379 from Lin-Language/fix/356-cell-leak-in-branch

fix(lower): free a var cell created in a branch block (sort of nullable records leak)
- Merge pull request #375 from Lin-Language/fix/nullable-record-phi-join

fix(ir): packed record on one arm of a nullable-record phi miscompiled
- Merge pull request #386 from Lin-Language/docs/sortby-vs-sort

docs: clarify sort vs sortBy
- Merge origin/master
- Merge pull request #393 from Lin-Language/fix/phi-repr-384-377

fix: union-receiver string read of a nullable record is a raw nullable struct (#384, #377)
- Merge remote-tracking branch 'origin/master' into fix/literal-type-narrowing
- Merge remote-tracking branch 'origin/master' into feat/object-invert
- Stage 9f: the ownership insertion pass is the default (LIN_RC_INSERT=0 opts out)

Default flipped; harnesses that meant 'the default path' pin LIN_RC_INSERT=0 (run_asan_case(insert:false), adversarial default_rc,
fuzz oracle 7); CI runs the corpus under LIN_RC_INSERT=0 as well; IR snapshots banked; ADR-126 addendum with the A/B. No lowerer
path is deleted here.
- Merge remote-tracking branch 'origin/master' into stage9/flip
- Flip review: pin the legacy path in the remaining harness sites, only "0" opts out, strict view rule limited to taken classes, snapshots re-banked, docs
- Merge remote-tracking branch 'origin/master' into stage9/flip

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #392 from Lin-Language/stage9/flip

stage 9f: the ownership insertion pass is the default (LIN_RC_INSERT=0 opts out)
- Merge remote-tracking branch 'origin/master' into feat/lin-update
- Merge pull request #387 from Lin-Language/feat/lin-update

feat: add lin update and lin version commands
- Merge remote-tracking branch 'origin/master' into fix/vscode-rerun-last-run
- Merge pull request #388 from Lin-Language/fix/vscode-rerun-last-run

fix(vscode): run tests through the test service so Rerun Last Run works
- Merge remote-tracking branch 'origin/master' into fix/lsp-empty-symbol-name
- Merge pull request #389 from Lin-Language/fix/lsp-empty-symbol-name

fix(lsp): skip declarations with empty names in documentSymbol
- Merge remote-tracking branch 'origin/master' into feat/object-invert

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #390 from Lin-Language/feat/object-invert

feat: add invert to std/object
- Merge origin/master into fix/sortby-key-ordering
- Merge pull request #391 from Lin-Language/fix/sortby-key-ordering

fix: sortBy orders boolean and array keys, rejects object keys
- Merge remote-tracking branch 'origin/master' into fix/literal-type-narrowing
- Merge pull request #394 from Lin-Language/fix/literal-type-narrowing

Literal-type narrowing, literal checking through branches, StopId[].fromJson, generic union inference, type printing
- Merge pull request #398 from Lin-Language/fix/395-union-dyn-key-leak

fix: leak of 16 bytes per union-receiver read with a literal-union key (#395)
- Merge origin/master
- Merge origin/master
- Merge pull request #396 from Lin-Language/ci/release-partial-upload

ci: upload release artifacts per platform and allow manual re-attach
- Merge pull request #402 from Lin-Language/fix/worker-reply-race-leaks

fix(runtime): worker reply data race and worker/withLock leaks
- Stage 9g: delete the LIN_RC_INSERT opt-out and the two-mode harnesses

The insertion pass always runs. rc_insert::enabled() is gone; run_asan_case* lose their insert parameter (always LIN_VERIFY_RC=exact), the adversarial suite runs each program once, fuzz oracle 7 and the legacy CI step are removed.
- Stage 9h: function-typed parameters are borrowed; tail-calling functions with callbacks are taken by the pass

Callers no longer retain a closure argument and callees no longer release it (a callee that keeps one retains it, as for any borrowed class). The 'tail-call function with function parameters' exclusion goes away. Exact model, unit tests and five IR snapshots updated.
- Merge origin/master into stage9/delete-legacy
- #397 review: merge master; literal expected outputs for the cases that compared default against default; stale comments; one build per case
- #397 review: fix the expected-output literals
- #399 review: a partial application owns its supplied arguments (capture descriptor, owned slots); update the stale comments
- #397 review: partial-application ownership fixes (nullable sum kind, fresh boxes stored directly, raw packed unions by repr, per-argument temps, closure kept alive for boxed functions, descriptor always emitted); extend the ASan test
- Merge pull request #397 from Lin-Language/stage9/delete-legacy

stage 9g: delete the LIN_RC_INSERT opt-out and the two-mode harnesses
- Stage 9i: delete the unused callback-convention analysis (param_conv)
- Merge stage9/delete-legacy into stage9/delete-param-conv
- Merge branch 'stage9/delete-legacy' into stage9/delete-param-conv
- Merge pull request #400 from Lin-Language/stage9/delete-param-conv

stage 9i: delete the unused param_conv analysis
- Stage 9j: audit the concurrency intrinsics and lin_string_from_utf8 as fresh results

Un-poisons every indirect call in a program that imports std/async (the return-alias fact is whole-program). Coverage 91.0% -> 91.8%. LIN_ALIAS_WHY=1 diagnostic.
- Merge stage9/delete-param-conv into stage9/audit-fresh-results
- Merge branch 'stage9/delete-param-conv' into stage9/audit-fresh-results
- Merge pull request #401 from Lin-Language/stage9/audit-fresh-results

stage 9j: audit concurrency intrinsics as fresh results (coverage 91.0% -> 91.8%)
- Stage 9k WIP: audit stream/fs/jq/regex/decimal/bignum fresh results
- Merge branch 'stage9/audit-fresh-results' into stage9/audit-stream-roots
- Stage 9k: whole-program return-alias facts (two-phase import lowering) and the audited stream/fs/jq/regex/decimal roots
- Merge branch 'stage9/audit-fresh-results' into stage9/audit-stream-roots
- #404 review: closed_world docs, finish_import_from_ir comments, tar_header audit note; 9k addendum under ADR-126
- Merge pull request #404 from Lin-Language/stage9/audit-stream-roots

stage 9k: whole-program return-alias facts + audited stream/fs/jq/regex/decimal roots (coverage 92.2% -> 96.1%)
- Merge pull request #405 from Lin-Language/fix/shared-get-unbox-shell

fix(codegen): free the unboxed box shell for get/withLock results
- Stage 9l: an unbox whose box is shell-freed is a view of the box (conversion 432 -> 167, coverage 96.1% -> 97.2%)
- Update the shell-freed-alias unit test; re-bank the shared_lock snapshot
- #413 review: a shell-freed unbox is a view only of a box that is a class (else left to the lowerer); unit test for the alias-box case; doc comments
- Merge pull request #408 from Lin-Language/fix/shared-sum-boxing

fix(codegen): box sum-typed values for shared/set/request/message (#406)
- Merge pull request #411 from Lin-Language/fix/410-sumproj-nonmatching

fix(codegen): report a type error when an AnyVal is narrowed to a sum it does not match (#410)
- Merge pull request #414 from Lin-Language/fix/409-shared-handle-release

fix(codegen): release local Shared handles at scope exit (#409)
- Merge pull request #416 from Lin-Language/fix/407-withlock-nullable-sum

fix(codegen): boxed-ABI wrapper releases an S | Null return (#407)
- Merge pull request #419 from Lin-Language/fix/ci-tsan-ir-snapshot

fix(ci): TSan stream unit test double release; re-bank shared_lock IR snapshot
- Merge pull request #421 from Lin-Language/perf/intern-ascii-tagged-fastpath

perf(runtime): intern ASCII charAt/at strings; split lin_tagged_release/clone fast paths
- Merge pull request #417 from Lin-Language/fix/415-threadpool-release

fix(runtime): refcount thread-pool handles; last release shuts the pool down (#415)
- Merge origin/master into stage9/take-conversions
- Merge pull request #413 from Lin-Language/stage9/take-conversions

stage 9l: an unbox whose box is shell-freed is a view of the box (coverage 96.1% -> 97.2%)
- Global stores consume
- Merge branch 'stage9/take-conversions' into stage9/immutable-globals
- Stage 9m: module-level global stores consume the reference (concrete heap values); RC residual statistics; ADR
- Re-bank the IR snapshots (13 drops: fewer releases)
- #418 review: record consumed global stores by slot (survives later operand renames); document the residual counter
- Merge stage9/take-conversions into stage9/immutable-globals
- Re-bank snapshots after merging master
- Merge pull request #418 from Lin-Language/stage9/immutable-globals

stage 9m: module-level global stores consume the reference; RC residual statistics (coverage 97.4%)
- Merge pull request #428 from Lin-Language/fix/lsp-dot-completion-multiline-string

fix(lsp): dot-completion with multi-line receivers
- Stage 9n: design note, a conservative fallback in the pass so the lowerer emits no RC (ADR-126 addendum)
- LIN_NO_LOWERER_RC measurement switch and its results (nullable records and sum nodes are not classes at all)
- Merge branch 'stage9/immutable-globals' into stage9/fallback-design
- Merge pull request #424 from Lin-Language/stage9/fallback-design

stage 9n: design for a conservative fallback in rc_insert (docs only)
- Merge pull request #425 from Lin-Language/fix/412-sum-narrow-checks

fix(codegen): validate AnyVal-to-sum narrowing (#412)
- Merge remote-tracking branch 'origin/master' into fix/cellset-sum-uaf
- Merge remote-tracking branch 'origin/master' into pr423
- Merge pull request #423 from Lin-Language/fix/403-worker-private-env

fix(runtime): give each worker a private deep copy of its handler's captured state (#403)
- Merge pull request #432 from Lin-Language/fix/rc-exact-moved-stream-capture

fix(rc_exact): a moved Stream closure capture is consumed into the closure
- Merge origin/master into fix/cellset-sum-uaf
- Merge pull request #431 from Lin-Language/fix/cellset-sum-uaf

fix(codegen): closure reassigning a captured sum-typed var is a use-after-free
- Merge pull request #435 from Lin-Language/fix/433-safe-callback-worker

test: a worker handler inside a for callback keeps a private var cell
- **#420**: Refcount worker handles
- Merge pull request #434 from Lin-Language/fix/420-v2

fix(runtime): refcount worker handles; last release closes without joining (#420)
- Merge pull request #438 from Lin-Language/fix/429-sumproj-int-range

fix: range-check AnyVal to sum integer payloads, key sum descriptors structurally
- Merge pull request #441 from Lin-Language/docs/439-fault-unwind-leak

docs: describe the caught-fault leak accurately (#439)
- Merge remote-tracking branch 'origin/master' into fix/422-boxed-function-owns-closure
- Merge remote-tracking branch 'origin/master' into fix/422-boxed-function-owns-closure
- Merge pull request #442 from Lin-Language/fix/422-boxed-function-owns-closure

fix(runtime): a boxed function owns its closure (#422)
- Also rewrite untaken CloneBox to Copy, strip only functions the pass ran on, count the residual before stripping, exact value 1; ADR wording
- Stage 10a: raw nullable sealed records are classes in the pass; ADR
- Stage 10a: ADR addendum
- Stage 10a: a call that provably mutates nothing does not pin views of its borrowed containers; raw nullable record reads out of unmanaged containers stay with the lowerer
- Stage 10a: the heap-mutation analysis only trusts callees of the module it ran over
- Merge origin/master into stage10/nullable-records
- Stage 10a review: unique-name Named resolution, CloneBox->Copy only when dst is untaken, spans in sync, call-leaves-heap tests and ADR
- Merge pull request #430 from Lin-Language/stage10/nullable-records

stage 10a: raw nullable sealed records are classes in the pass; LIN_NO_LOWERER_RC fixes
- Merge pull request #443 from Lin-Language/fix/440-sumproj-int-followups

fix(codegen): inline sumproj integer range check; check IntLit fields (#440)
- Merge pull request #445 from Lin-Language/fix/437-papp-union-closure

fix(lower): boxing a read of a named binding drops only the read's registration (#437)
- Merge pull request #444 from Lin-Language/chore/bench-ab

chore(bench): scripts/bench_ab.sh, interleaved ref-vs-ref perf gate
- Merge pull request #449 from Lin-Language/perf/worker-roundtrip-scalar-reply

perf(runtime): scalar worker replies and cached-box messages cross threads without a copy
- Merge pull request #448 from Lin-Language/stage10/flat-array-managed

perf(rc): flat-array stage 9 - model Iterator-typed array boxes in rc_insert
- Merge pull request #450 from Lin-Language/chore/bench-ab-pin

chore(bench): bench_ab pins thread-heavy programs and compares their p25
- Stage 10b: sum nodes and nullable sum nodes are classes (a sum-node literal consumes its recursive children; a boxed sum node stays with the lowerer)
- Stage 10b: whole-program heap-mutation facts, leaf runtime calls; ADR
- Merge origin/master into stage10/sum-nodes
- Stage 10b review: sum reads out of non-sum containers stay with the lowerer, sum-node literal decided by the repr, audited leaf-runtime allowlist, doc fixes, tests
- Stage 10b review: the container of a sum read left to the lowerer stays with the lowerer
- Stage 10b review: only a TAGGED slot's sum read is left to the lowerer (a raw slot is a borrowed read)
- Merge pull request #447 from Lin-Language/stage10/sum-nodes

stage 10b: sum nodes and nullable sum nodes are classes in rc_insert; whole-program heap-mutation facts
- Merge pull request #452 from Lin-Language/docs/372-generic-wrapper-copies

docs: a record stored in an anonymous generic record is a copy (ADR-131, #372)
- Merge pull request #456 from Lin-Language/bench/gtfs-loader-row-type

perf(bench): type the RAPTOR loader's CSV rows instead of AnyVal
- Merge remote-tracking branch 'origin/master' into fix/455-is-record-anyval
- Merge pull request #458 from Lin-Language/fix/455-is-record-anyval

fix(match): is R on sum-node unions with AnyVal fields; null AnyVal field is present (#455)
- Merge pull request #457 from Lin-Language/stdlib/ffi-return-typing

fix(stdlib): type the boxed-union FFI returns; fix process.loadAverage
- Merge origin/master into fix/460-map-raw-leak
- Merge master into stage10/flip-prep
- Merge pull request #461 from Lin-Language/stage10/flip-prep

perf(ir): rc_insert owns the scalar-other shell hand-off (fixes entries double free)
- Opaque handle types
- Merge remote-tracking branch 'origin/master' into checker/opaque-handle-types
- Merge remote-tracking branch 'origin/master' into checker/opaque-handle-types

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #465 from Lin-Language/checker/opaque-handle-types

feat(stdlib): nominal opaque handle types for Worker, ThreadPool, Emitter
- Merge origin/master into fix/460-map-raw-leak
- Merge remote-tracking branch 'origin/master' into stage10/sealed-array-box
- Merge remote-tracking branch 'origin/master' into stage10/sealed-array-box
- Merge origin/master into stage10/sealed-array-box
- Merge origin/master into stage10/sealed-array-box
- Merge pull request #474 from Lin-Language/fix/468-lambda-anyval

fix(check): reject a function widening to AnyVal (#468, #473)
- Merge origin/master into fix/459-index-exact
- Merge origin/master into fix/459-index-exact
- Merge pull request #462 from Lin-Language/fix/459-index-exact

fix(rc_exact): sealed record runtime-key Index is a fresh +1 result (#459)
- Merge origin/master into stage10/sealed-array-box
- Merge pull request #451 from Lin-Language/stage10/sealed-array-box

perf(rc): model SealedArrayBox conversions in rc_insert and rc_exact
- Merge origin/master into fix/460-map-raw-leak
- Merge pull request #463 from Lin-Language/fix/460-map-raw-leak

fix(entries): free raw key/value box shells in typed-map entries callbacks (#460)
- Merge origin/master into fix/470-nullable-sum-repr
- Merge pull request #471 from Lin-Language/fix/470-nullable-sum-repr

fix(repr): nullable sum narrowed to Null merges as a NullableSumNode (#470)
- Merge remote-tracking branch 'origin/master' into stdlib/anyval-typing-a
- Merge origin/master into stdlib/anyval-typing-a (restore master's compiler files)
- Merge remote-tracking branch 'origin/fix/460-map-raw-leak' into fix/453-sum-spread-leak
- Merge origin/master into fix/453-sum-spread-leak
- Merge origin/master into fix/453-sum-spread-leak
- Merge origin/master into fix/453-sum-spread-leak
- Merge origin/master into fix/453-sum-spread-leak
- Merge pull request #464 from Lin-Language/fix/453-sum-spread-leak

fix(lower): release the boxed object a spread sum literal is projected from on return (#453)
- Merge origin/master into stdlib/anyval-typing-a
- Merge pull request #454 from Lin-Language/stdlib/anyval-typing-a

feat(stdlib): type the AnyVal sites in iter/test/regex
- Merge remote-tracking branch 'origin/master' into feat/parameterised-opaque
- Merge remote-tracking branch 'origin/master' into stdlib/477-parallel-event-types
- **#477**: Type parallel, remove stdlib Function-to-AnyVal exemptions
- Merge remote-tracking branch 'origin/master' into res-480
- **#476**: Merge generic argument bindings with the checker's precedence
- Merge origin/master into checker/generic-fn-as-value
- Merge #475 (generic fn as value) into #476 branch
- Merge remote-tracking branch 'origin/checker/generic-fn-as-value' into checker/476-generic-widening
- Merge remote-tracking branch 'origin/master' into res-467
- Merge origin/master into fix/472-anyval-match-leak
- Merge pull request #479 from Lin-Language/fix/472-anyval-match-leak

fix(lower): AnyVal-returning match with object-literal arms no longer leaks (#472)
- Merge remote-tracking branch 'origin/master' into res-467
- Merge pull request #467 from Lin-Language/stage10/return-alias

perf(ir): a record round trip of a union param is not a return alias (98 -> 24 'may return its union argument' classes)
- Merge origin/master into checker/476-generic-widening
- Fix merge: restore closing brace
- Merge pull request #478 from Lin-Language/checker/476-generic-widening

fix(ir): monomorphizer merges generic argument bindings with the checker's precedence (#476)
- Merge origin/master into fix/477-typed-parallel-event
- Merge pull request #480 from Lin-Language/fix/477-typed-parallel-event

feat(stdlib): type std/async parallel and std/event handles (#477)
- Merge remote-tracking branch 'origin/master' into res-482
- Merge pull request #482 from Lin-Language/fix/466-opaque-cache-display

fix(check): disambiguate cache-loaded same-named opaque types in diagnostics (#466)
- Merge origin/master into fix/literal-cache-leak
- Merge pull request #485 from Lin-Language/fix/literal-cache-leak

fix(runtime): keep the literal-string intern map reachable so interned names are not ASan leaks (#484)
- Merge origin/master into fix/std-test-is-testfail
- Merge pull request #487 from Lin-Language/fix/std-test-is-testfail

refactor(stdlib): std/test uses match ... is, not x["type"] ==
- Merge origin/master into feat/parameterised-opaque
- Merge origin/master into checker/anyval-generic-binding
- Merge origin/master into checker/anyval-generic-binding; drop the unreachable callable binding (functions cannot widen to AnyVal since #474)
- Merge origin/master into checker/anyval-generic-binding
- Merge origin/master (#478 generic widening) into checker/anyval-generic-binding; weak_anyval_bind runs after merge_arg_subs and seed_subs
- Merge remote-tracking branch 'origin/master' into fix/488-is-expr-sum-variants
- Merge origin/master into fix/488-is-expr-sum-variants
- Merge origin/master (#487, #485) into fix/488-is-expr-sum-variants
- Merge pull request #491 from Lin-Language/fix/488-is-expr-sum-variants

fix(lower): x is R shares the match-arm runtime test for sum variants
- Merge remote-tracking branch 'origin/master' into res-469
- Merge pull request #469 from Lin-Language/checker/anyval-generic-binding

feat(stdlib): bind a bare AnyVal argument to generic tuple/function params; drop AnyVal sort copies in std/array
- Merge origin/master into stage10/phi-linked
- Merge origin/master into stage10/phi-linked
- Wip nested reproject
- Merge origin/master into fix/481-recursive-record-reproject
- Merge remote-tracking branch 'origin/master' into res-504
- Merge pull request #504 from Lin-Language/fix/intern-pointer-key

fix: stop runtime unit tests freeing named descriptors that the literal intern table points at
- Merge origin/master into fix/481-recursive-record-reproject
- Merge pull request #483 from Lin-Language/fix/481-recursive-record-reproject

fix(codegen): re-project a narrower packed record into a self-recursive alias (#481)
- Merge remote-tracking branch 'origin/master' into res-494
- Merge pull request #494 from Lin-Language/fix/490-if-reproject

fix(codegen,lower): re-project a reordered nullable record merged through if/match
- Merge remote-tracking branch 'origin/master' into res-499
- Merge pull request #499 from Lin-Language/stage10/phi-linked

perf(ir): rc_insert takes the phi and conversion groups (98.00% -> 99.09% coverage; NO_LOWERER_RC failures 122 -> 53)
- Merge origin/master into stdlib/anyval-group-a
- Merge pull request #496 from Lin-Language/stdlib/anyval-group-a

refactor(stdlib): type the AnyVal group (a) sites
- Merge remote-tracking branch 'origin/master' into res-506
- Merge pull request #506 from Lin-Language/fix/500-json-array-leak

fix: free the element box shell when parsing JSON arrays
- Merge origin/master into fix/495-arg-reproject; resolve Named(T) | Null targets in the shared NullableRecordTarget predicate

#499 made codegen and rc_insert share conv::nullable_record_target_is_identity,
which treated a Named("T") | Null target as identity while codegen
re-projected it. Both sides now resolve the target through one lin-check
resolver, Type::nullable_record_fields (inline form, or the record-alias
registry for the alias form); codegen's named_nullable_record reads it first.
- Merge remote-tracking branch 'origin/master' into res-498
- Merge origin/fix/495-arg-reproject
- Merge remote-tracking branch 'origin/master' into stage10/union-view
- Merge stage10/phi-linked into stage10/union-view
- Merge remote-tracking branch 'origin/master' into stage10/union-view
- Merge remote-tracking branch 'origin/master' into res-509
- Merge remote-tracking branch 'origin/master' into fix/492-record-width

# Conflicts:
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge remote-tracking branch 'origin/master' into fix/492-record-width

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge origin/master into fix/492-record-width
- Merge pull request #505 from Lin-Language/fix/492-record-width

fix(check): an open record type cannot fill a missing optional field (ADR-138)
- Merge remote-tracking branch 'origin/master' into res-509b
- Merge pull request #509 from Lin-Language/fix/497-fetch-headers

fix: send fetchWith options.headers
- Merge remote-tracking branch 'origin/master' into res-512
- Merge pull request #512 from Lin-Language/fix/stream-window-shell-leak

fix: free the cloned box shell in stream sliding/pairwise windows
- Merge remote-tracking branch 'origin/master' into res-514
- Merge pull request #514 from Lin-Language/stage10/union-view

perf(ir): rc_insert covers not-single-def and union views (stage 10d)
- Merge remote-tracking branch 'origin/master' into res-498c
- Merge pull request #498 from Lin-Language/fix/495-arg-reproject

fix(lower,codegen): re-project a reordered nullable record passed as an argument or stored into a recursive slot (#495)
- Merge remote-tracking branch 'origin/master' into res-515
- Merge pull request #515 from Lin-Language/stdlib/anyval-group-c

refactor(stdlib): type the fixed-shape runtime FFI returns (AnyVal group c)
- Merge origin/master into feat/parameterised-opaque
- Merge pull request #489 from Lin-Language/feat/parameterised-opaque

feat: parameterised opaque handle types, Worker<Msg, Reply> and Emitter<T, S> (ADR-137)
- Merge origin/master into fix/493-match-array-on-sum; share could_hold_record with expr.rs
- Merge origin/master into fix/493-match-array-on-sum
- Merge origin/master into fix/493-match-array-on-sum
- Merge pull request #503 from Lin-Language/fix/493-match-array-on-sum

fix(lower): non-record match arms over a raw sum never match (#493)
- Merge origin/master into feat/anyval-checker-gaps
- Merge origin/master into fix/510-http-response-leak
- Merge remote-tracking branch 'origin/master' into res-513b
- Merge pull request #513 from Lin-Language/fix/510-http-response-leak

fix: release the HTTP response headers map after storing it
- Merge origin/master into feat/anyval-checker-gaps
- Merge remote-tracking branch 'origin/master' into stage10/ret-alias
- Deep reprojection (#501)
- Merge fix/495-arg-reproject into fix/501-deep-reproject
- Merge remote-tracking branch 'origin/master' into fix/501-deep-reproject

# Conflicts:
#	docs/DECISIONS.md
- Merge origin/master into fix/501-deep-reproject
- Merge pull request #521 from Lin-Language/fix/501-deep-reproject

fix(codegen): re-project a reordered recursive nullable record deeply (#501)
- Merge remote-tracking branch 'origin/master' into mq-526
- Merge pull request #526 from Lin-Language/stage10/ret-alias

perf(ir): rc_insert covers returned unions, workers and freeze (stage 10e)
- Merge origin/master into feat/anyval-checker-gaps
- Merge remote-tracking branch 'origin/master' into stdlib/ffi-record-desc

# Conflicts:
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge remote-tracking branch 'origin/master' into stdlib/ffi-record-desc
- Merge remote-tracking branch 'origin/master' into stdlib/ffi-record-desc

# Conflicts:
#	crates/lin-runtime/src/sealed.rs
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge origin/master into fix/leaks-bundle
- Merge remote-tracking branch 'origin/master' into mq-532
- Merge pull request #532 from Lin-Language/fix/leaks-bundle

fix(rc): unused array-pattern element, nullable-record if-merge and nested field-set leaks (#502, #523, #524)
- Merge remote-tracking branch 'origin/master' into mq-522
- Merge stage10/ret-alias (with master) into stage10/view-lifetimes
- Merge remote-tracking branch 'origin/master' into mq-531
- Merge remote-tracking branch 'origin/master' into mq-531
- Merge pull request #531 from Lin-Language/stage10/view-lifetimes

fix(ir): a borrowed read is not kept as a view across a call that may change its container (#519)
- Merge remote-tracking branch 'origin/master' into mq-522
- Merge pull request #522 from Lin-Language/stdlib/ffi-record-desc

refactor(stdlib): runtime builds regex Match and fs FileStat in the caller's sealed layout (ADR-139)
- Merge origin/master into feat/anyval-checker-gaps
- Merge origin/master into fix/511-named-nullable-conv
- Merge branch 'stdlib/ffi-record-desc' into fix/518-regex-refcount

# Conflicts:
#	crates/lin-check/src/resolve.rs
- Merge branch 'stdlib/ffi-record-desc' into fix/518-regex-refcount

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into mq-528
- Merge remote-tracking branch 'origin/master' into mq-533
- Merge remote-tracking branch 'origin/master' into mq-533
- Merge pull request #533 from Lin-Language/stage10/untaken

fix(ir): take the audited tail of untaken ownership classes (stage 10g)
- Merge remote-tracking branch 'origin/master' into mq-528
- Merge pull request #528 from Lin-Language/fix/518-regex-refcount

fix(runtime): free compiled regex patterns; Regex is a refcounted handle
- Merge remote-tracking branch 'origin/master' into mq-545
- Merge branch 'stdlib/ffi-record-desc' into stdlib/ffi-record-desc-2

Register the second batch of runtime-built record decls (http fetch/fetchWith,
url parse, udp/tcp, exec/shell, memInfo) in RUNTIME_RECORD_FFI and the
runtime_record_ffi! signature list, keep the strict check_runtime_fields, and
take this branch's sealed-record http response builder.
- Merge remote-tracking branch 'origin/master' into mq-530
- Merge remote-tracking branch 'origin/master' into mq-530

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #530 from Lin-Language/stdlib/ffi-record-desc-2

refactor(stdlib): runtime builds http/url/net/process records in the caller's sealed layout
- Merge remote-tracking branch 'origin/master' into mq-545
- Merge pull request #545 from Lin-Language/fix/511-named-nullable-conv

fix(ir): resolve Named | Null nullable records in the conversion table and repr (#511)
- Merge remote-tracking branch 'origin/master' into mq-543

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #543 from Lin-Language/fix/asan-runtime-lookup

fix: LIN_SANITIZE=address must not silently fall back to the normal runtime
- Merge origin/master into feat/anyval-checker-gaps
- Merge origin/master into stage10/flat-first

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into mq-546
- Merge pull request #546 from Lin-Language/stage10/flat-first

refactor(ir): settle flat-nullable representation before ownership (stage 10)
- Merge origin/master into feat/anyval-checker-gaps
- Merge remote-tracking branch 'origin/master' into fix/547-nr-phi-layout

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into mq-551
- Merge remote-tracking branch 'origin/fix/511-named-nullable-conv' into stage10/rc-conv-classes
- Merge remote-tracking branch 'origin/master' into mq-550
- Merge pull request #550 from Lin-Language/stage10/rc-conv-classes

feat(rc): rc_insert takes the Null, Named-record, nullable-sum and sum-node conversion classes and the raw Named | Null class (stage 9)
- Merge remote-tracking branch 'origin/master' into mq-551
- Merge pull request #551 from Lin-Language/fix/547-nr-phi-layout

fix: project a boxed value stored into a recursive record's Named | Null field (#547)
- Merge remote-tracking branch 'origin/master' into pr529-fix
- Merge remote-tracking branch 'origin/master' into fix/538-539-destructure-rc

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into mq-549

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #549 from Lin-Language/fix/538-539-destructure-rc

fix: destructured/matched recursive record fields through if-merges (#538) and array-pattern element leaks (#539)
- Merge remote-tracking branch 'origin/master' into pr529-fix
- **ir**: Track boxed scalar unions; boxed FlatUnionBox crossing is an alias
- Merge stage10/flat-first into stage10/flat-union-box
- Merge remote-tracking branch 'origin/master' into stage10/flat-union-box
- Merge origin/stage10/rc-conv-classes into stage10/flat-union-box
- Merge remote-tracking branch 'origin/master' into stage10/flat-union-box
- Merge remote-tracking branch 'origin/master' into stage10/rc-maxmin-objrest
- Merge remote-tracking branch 'origin/master' into mq-559
- Merge pull request #559 from Lin-Language/stage10/rc-maxmin-objrest

fix(ir): take object rest, union stores into dynamic containers and the generic max/min merge in rc_insert
- Merge remote-tracking branch 'origin/master' into mq-562
- Merge pull request #562 from Lin-Language/stage10/flat-union-box

fix(ir): track boxed scalar unions and flat-union crossings in rc_insert and the exact model
- Merge remote-tracking branch 'origin/master' into pr529-fix
- Merge remote-tracking branch 'origin/master' into stage10/rc-nullable-tail-561
- Merge remote-tracking branch 'origin/stage10/rc-maxmin-objrest' into stage10/tco-slots
- Merge remote-tracking branch 'origin/stage10/tco-slots' into tmp/561-with-tco
- Merge remote-tracking branch 'origin/master' into stage10/tco-slots
- Merge remote-tracking branch 'origin/stage10/tco-slots' into stage10/rc-nullable-tail-561
- Merge origin/stage10/tco-slots (boxed nullable-record release fix) into stage10/rc-nullable-tail-561
- Merge origin/master into fix/554-anyval-destructure-leak; fold in #549 review nits
- Merge remote-tracking branch 'origin/master' into mq-565

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #565 from Lin-Language/fix/554-anyval-destructure-leak

fix: release the box a field destructured or matched out of an AnyVal/union value reads (#554)
- Merge remote-tracking branch 'origin/master' into mq-575
- Merge pull request #575 from Lin-Language/stage10/tco-slots

fix(ir): tail-call null slots, fresh reads and int-literal field boxes are owned by rc_insert
- Merge remote-tracking branch 'origin/master' into mq-579

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #579 from Lin-Language/stage10/rc-nullable-tail-561

fix(ir): #561 fallback-literal phi leak and the int-keyed map read through a union box (stage 9)
- Merge pull request #618 from Lin-Language/perf/608-inline-literal-eq

perf: inline string compares against literals
- Merge pull request #619 from Lin-Language/perf/602-static-heap-desc

perf: pass static heap descriptors to record-array allocation
- Typed sortBy/minBy/maxBy
- Merge pull request #629 from Lin-Language/perf/595-typed-sortby-minby

perf: typed minBy/maxBy fold and index-permutation sortBy
- Merge pull request #641 from Lin-Language/fix/frozen-record-literal-leak

fix: keep frozen graph roots reachable so LeakSanitizer does not report them
- Merge pull request #644 from Lin-Language/fix/shared-set-asan-leak

fix: release the boxed sealed-record argument after shared()/set()
- Merge pull request #628 from Lin-Language/perf/588-closure-record-box

perf: box same-layout records by pointer across the closure ABI
- Merge pull request #617 from Lin-Language/perf/603-map-capacity-check

perf: inline LinMap capacity check
- Merge pull request #627 from Lin-Language/perf/587-structural-callback-spec

perf: specialise higher-order functions per known callback, not by name list
- Merge pull request #681 from Lin-Language/test/rebank-snapshots-after-617-627

test: re-bank IR snapshots after #617 and #627
- Merge pull request #666 from Lin-Language/fix/imported-generic-callback-forward

fix: specialise generic siblings referenced from re-homed imported generic bodies
- Merge pull request #680 from Lin-Language/perf/591-sum-array-packed

perf: store sum array elements packed and read them without allocating
- Merge pull request #620 from Lin-Language/perf/598-hash-word

perf: O(1) charCode/at/length on ASCII strings via a cached ASCII state
- Merge pull request #633 from Lin-Language/fix/empty-array-return-flat

fix: empty array literal adopts declared flat element type on return
- Merge pull request #667 from Lin-Language/fix/value-key-box-leak

fix: release the boxed argument after hash() and toJson()
- Merge pull request #623 from Lin-Language/perf/585-typed-push-scalar

perf: inline flat-array push for statically flat scalar arrays
- Merge pull request #685 from Lin-Language/fix/684-lin-test-bin-race

fix: concurrent lin test runs no longer overwrite each other's binaries
- Merge pull request #650 from Lin-Language/fix/imported-closure-val-link

fix: initialise imported vals once; link imported closure vals
- Repeat the compare pipeline workload over shifted ranges
- Scale cross-language workloads to roughly 1-2s in Lin
- Scale compare parallel and recursion workloads
- Drop python from default LANGS, shrink revcomp to ~0.8GB, fix stale interp and dijkstra docs
- Merge pull request #640 from Lin-Language/bench/expand-and-deepen

test: deepen cross-language benchmark workloads to ~1-2s in Lin
- Lengthen sub-200ms Lin regression benchmarks to roughly 0.5-2s
- Add multifile_hotloop with hot loops in an imported module
- Repeat closures, object_access and string_build instead of growing their arrays
- Lengthen the four array benchmarks by raising n, keep their original shape; fix stale expected-result comments
- Merge pull request #646 from Lin-Language/bench/lin-only

test: lengthen Lin-only benchmarks and add a multi-file hot-loop benchmark
- Merge pull request #689 from Lin-Language/test/rebank-multifile-hotloop

test: re-bank the multifile_hotloop IR snapshot
- Merge pull request #645 from Lin-Language/fix/async-fault-cannot-unwind

fix: make fault-reachable runtime functions extern C-unwind
- Merge pull request #669 from Lin-Language/fix/csv-intern-lsan-root

fix: keep the CSV intern table's immortal strings reachable in the ASan runtime
- Merge pull request #636 from Lin-Language/ci/leak-count-runtime-before-tests

ci: build the leak-count runtime before the tests
- Merge pull request #690 from Lin-Language/fix/unwind-abi-sumnode-projector

fix(runtime): make fault-reachable sum-node, sort-key and async functions extern C-unwind
- Merge pull request #637 from Lin-Language/fix/634-arrayalloc-record-length

fix: fault instead of segfault when arrayAllocate null slots are converted to a record array
- Add closures cross-language workload
- Add optres cross-language workload
- Add bytecode cross-language workload
- Add analytics cross-language workload
- Add csvparse cross-language workload
- Add hashjoin cross-language workload
- Resize analytics, csvparse and hashjoin to run about 1s in Lin
- Tidy new compare workloads (val maps, shared Rc closures, naming, workload count)
- Merge pull request #647 from Lin-Language/bench/new-workloads

test: add closures, optres, bytecode, analytics, csvparse and hashjoin cross-language workloads
- Merge bench/expand-and-deepen (#647 workloads)
- Merge pull request #691 from Lin-Language/bench/land-647-workloads

test: land the closures/optres/bytecode/analytics/csvparse/hashjoin workloads (#647) on master
- Merge pull request #671 from Lin-Language/fix/leaks-652

fix: a sum-typed variant field takes over the child node's reference
- Merge remote-tracking branch 'origin/master' into pr529-fix

# Conflicts:
#	benchmarks/ir-snapshots/compare__dijkstra__dijkstra.txt
#	crates/lin-ir/src/monomorphize.rs
- Merge origin/master into fix/563-567-pattern-unroll
- Merge origin/master into fix/563-567-pattern-unroll
- Merge remote-tracking branch 'origin/master' into fix/563-567-pattern-unroll
- Merge branch 'master' into fix/sum-array-hash-keys-asan
- Merge pull request #687 from Lin-Language/fix/sum-array-hash-keys-asan

fix: correct the sum-array hash test and run it without ASan
- Merge remote-tracking branch 'origin/master' into fix/563-567-pattern-unroll
- Merge remote-tracking branch 'origin/master' into worktree-agent-aa6c0b58ef2722ebe
- Merge remote-tracking branch 'origin/master' into fix/566-569-named-elem

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into fix/555-recursive-record-array
- Merge remote-tracking branch 'origin/master' into fix/555-recursive-record-array

# Conflicts:
#	crates/lin-codegen/src/codegen/intrinsics.rs
- Runner size sweep (to be reverted)
- Revert "EXPERIMENT: runner size sweep (to be reverted)"

This reverts commit 7882fd8ff94cb9fce6d2db3763ae58577d859934.
- Merge pull request #693 from Lin-Language/ci/speedup

ci: speed up CI (Blacksmith runners, lld linking, cache and path gating)
- Merge branch 'master' into fix/555-recursive-record-array
- Merge pull request #570 from Lin-Language/fix/555-recursive-record-array

fix: generic over a recursive record array segfault (#555) and sum discard leak (#556)
- Merge origin/master into fix/563-567-pattern-unroll
- Merge origin/master into stage10/flip-all
- Merge stage10/flip-all into the stage-10i takes

# Conflicts:
#	crates/lin-ir/src/rc_insert_tests.rs
- Merge origin/master into stage10/rc-578-boxed-nr-projection

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/stage10/flip-all' into stage10/rc-578-boxed-nr-projection
- Merge remote-tracking branch 'origin/stage10/rc-578-boxed-nr-projection' into stage10/flip-all
- Merge remote-tracking branch 'origin/master' into stage10/flip-all
- Merge remote-tracking branch 'origin/master' into stage10/rc-cell-read-consumed
- Merge pull request #703 from Lin-Language/stage10/flip-all

feat(ir)!: rc_insert owns all reference counting; the lowerer's RC is opt-in (stage 9)
- Merge origin/master into fix/563-567-pattern-unroll
- Merge pull request #615 from Lin-Language/fix/563-567-pattern-unroll

fix: unroll array-pattern elements, bind nullable-sum pattern children raw, null-propagate nullable-record destructures (#563, #567, #573)
- Merge remote-tracking branch 'origin/master' into pr529-fix

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge branch 'master' into perf/677-pattern-literal-compare
- Merge pull request #679 from Lin-Language/perf/677-pattern-literal-compare

perf: inline pattern literal compares instead of boxing the literal
- Merge branch 'master' into fix/map-eq-int-vs-dense
- Merge branch 'master' into fix/map-eq-int-vs-dense
- Merge pull request #688 from Lin-Language/fix/map-eq-int-vs-dense

fix: lin_map_eq compares SwissTable int map against dense map correctly
- Merge branch 'master' into perf/676-sortby-index-sort
- Merge pull request #678 from Lin-Language/perf/676-sortby-index-sort

perf: sortBy uses a runtime index sort instead of a closure-comparator merge sort
- Merge branch 'master' into fix/string-hash-cache-through-shared-ref
- Merge pull request #630 from Lin-Language/fix/string-hash-cache-through-shared-ref

fix: write the string hash cache through a raw pointer, not a shared reference
- Merge origin/master into fix/566-569-612
- Merge origin/master into fix/566-569-612
- Merge pull request #705 from Lin-Language/fix/566-569-612

fix: project recursive-record Named elements and Named|Null type args at the boundary (#566 #569 #612)
- Merge pull request #698 from Lin-Language/fix/sum-var-field-write-segfault

fix(check): reject field writes through a sum-typed value
- Revert "Merge pull request #678 from Lin-Language/perf/676-sortby-index-sort"

This reverts commit becd179a4e189abf4441a427d16dbd19b591673a, reversing
changes made to fb61870c27a26722cdf98c1514334e4101ee06ee.
- Merge pull request #719 from Lin-Language/revert/678-sortby-exact-leak

revert: sortBy index sort (#678) leaks under the exact RC verifier
- Merge branch 'master' into ci/cache-prune
- Merge pull request #715 from Lin-Language/ci/cache-prune

ci: cache only third-party artifacts (stale workspace crates after cache restore)
- Merge branch 'master' into feat/anyval-checker-gaps
- Pointer-backed record array slice/copy fast paths
- Merge branch 'master' into perf/596-record-array-copies
- Merge remote-tracking branch 'origin/master' into perf/596-record-array-copies
- Merge branch 'master' into perf/596-record-array-copies
- Merge pull request #625 from Lin-Language/perf/596-record-array-copies

perf: pointer-copy fast paths for record-array slice/copy
- Merge branch 'master' into fix/leaks-658
- Merge pull request #672 from Lin-Language/fix/leaks-658

fix: a partial-application wrapper releases the sum node it boxes and returns
- Merge pull request #622 from Lin-Language/perf/600-inline-tagged-slot-stores

perf: inline tagged-slot stores for scalars, strings, arrays and maps
- Merge pull request #694 from Lin-Language/fix/692-sum-chain-quadratic

perf: build sum-type chains through a var or reduce in O(1) per step (#692)
- Reapply "Merge pull request #678 from Lin-Language/perf/676-sortby-index-sort"

This reverts commit eeaaea904fc1301bfcbf9e0e61d36922ee3cb724.
- Merge pull request #720 from Lin-Language/perf/676-reland

perf: re-land sortBy runtime index sort without the exact-RC leak
- Merge pull request #696 from Lin-Language/fix/leaks-663

fix: project a wider record into a typed map's value layout at the store
- Merge pull request #721 from Lin-Language/test/topic-modules

test: topic modules for new integration tests
- Merge branch 'master' into perf/601-typed-eq
- Merge remote-tracking branch 'origin/master' into bot/675

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #675 from Lin-Language/perf/601-typed-eq

perf: typed structural equality for records, sums, record arrays and union-vs-literal
- Merge pull request #683 from Lin-Language/perf/586-typed-closure-entry

perf: typed closure entry point for scalar and string signatures
- Merge origin/master into fix/sum-push-consume

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #695 from Lin-Language/fix/sum-push-consume

fix: pushing a raw sum node into a sum array consumes the caller's reference
- Merge pull request #616 from Lin-Language/perf/599-inline-array-length

perf: open-code array length as an inline header load
- Merge remote-tracking branch 'origin/master' into pr529-fix

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge origin/master into fix/708
- Merge remote-tracking branch 'origin/master' into worktree-agent-a8c1c48cb8ab5f5a8
- Merge origin/master into fix/708-untaken-fallback
- Merge remote-tracking branch 'origin/master' into m712
- Merge pull request #712 from Lin-Language/fix/708-untaken-fallback

fix(ir): keep the lowerer's RC for classes rc_insert leaves untaken, and report them (#708)
- Merge remote-tracking branch 'origin/master' into pr529-fix
- Generated per-type sealed drop
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed
- Merge remote-tracking branch 'origin/master' into fix/507-open-into-packed
- Merge remote-tracking branch 'origin/master' into fix/507-open-into-packed

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into fix/507-open-into-packed

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge origin/master into fix/507-open-into-packed
- Merge origin/master into fix/507-open-into-packed
- Merge pull request #517 from Lin-Language/fix/507-open-into-packed

fix(ir): keep anon-layout specialisation results packed and release open-record reads (#507, #516)
- Merge pull request #725 from Lin-Language/test/700-leakcount-stale

test: rebuild the leak-count runtime when lin-runtime sources change (#700)
- Merge origin/master into perf/582-typed-drop

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__closures__closures.txt
#	benchmarks/ir-snapshots/compare__interp__interp.txt
#	benchmarks/ir-snapshots/micro_array_push_index.txt
#	benchmarks/ir-snapshots/micro_record_array_alloc.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_records.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_returns.txt
#	benchmarks/ir-snapshots/micro_sum_array_read.txt
#	benchmarks/ir-snapshots/micro_sum_var_chain.txt
#	benchmarks/ir-snapshots/object_access.txt
#	benchmarks/ir-snapshots/record_nullable_fields.txt
#	docs/PERFORMANCE.md
- Merge pull request #632 from Lin-Language/perf/582-typed-drop

perf: generate per-type drop functions for sealed records and sum nodes
- Merge remote-tracking branch 'origin/master' into pr529-fix

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge pull request #529 from Lin-Language/feat/anyval-checker-gaps

fix: AnyVal into a concrete slot is a checked unbox (#536); unwrapOr is <T, D>(T | Error | Null, D): T | D (ADR-142, ADR-143)
- Anon call-result packedness follows the re-specialised callee (#724)
- Merge origin/master
- Escaping closures keep declared signatures in anon specs (#724 item 2)
- Recursive record array boundaries (#710, #714, #713)
- Merge origin/master
- Merge pull request #727 from Lin-Language/fix/anon-call-results-recursive-array-boundaries

fix: anon-layout call results, recursive record array boundaries and #516 closure shapes (#724, #710, #714)
- Merge pull request #731 from Lin-Language/perf/609-const-aggregates

perf: emit read-only empty array literals as an immortal constant
- Merge branch 'master' of github.com:Lin-Language/Lin into perf/595-typed-sum
- Merge origin/master into perf/583-584-alloc-visible

# Conflicts:
#	benchmarks/ir-snapshots/record_nullable_fields.txt
- Merge pull request #735 from Lin-Language/perf/604-interp

perf: single-allocation typed string interpolation
- Merge origin/master into perf/583-584-alloc-visible

# Conflicts:
#	benchmarks/ir-snapshots/micro_record_eq.txt
#	benchmarks/ir-snapshots/record_array_scan.txt
- Merge pull request #734 from Lin-Language/perf/583-584-alloc-visible

perf: LLVM-visible, non-zeroing record and sum-node allocation
- Merge origin/master into perf/595-typed-sum

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
- Merge pull request #732 from Lin-Language/perf/595-typed-sum

perf: typed sum/product and direct numeric-key sortBy permutation
- Refresh hash comments, rename map_get_int_into, document the per-site slot, name the homogeneous stride
- Merge origin/master into perf/603-map-internals

# Conflicts:
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
#	benchmarks/ir-snapshots/cse_field_reads.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_records.txt
#	benchmarks/ir-snapshots/micro_stdlib_ffi_url.txt
- Merge pull request #745 from Lin-Language/perf/603-map-internals

perf: LinMap hash, scalar set fast path, int get without TLS, unzeroed slots
- Merge origin/master into fix/648-sum-map-field-drop

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge pull request #749 from Lin-Language/fix/648-sum-map-field-drop

test: pin sum variant map field drop
- Merge pull request #746 from Lin-Language/worktree-agent-aab5677e30956f202

fix: generic specialised across modules can call an overloaded sibling
- Merge pull request #751 from Lin-Language/fix/748-generic-body-overload-rigid-typevar

fix: an overloaded call with a type-parameter argument binds the generic member
- Merge pull request #754 from Lin-Language/fix/scalar-literal-generic-sibling

fix: kept generic originals specialise calls to generic siblings at concrete types
- Merge pull request #771 from Lin-Language/fix/657-message-box-shell

fix: free the box shell of an unsealed object sent to a worker
- Merge pull request #769 from Lin-Language/perf/609-const-tables

perf: emit read-only constant scalar tables as immortal rodata
- Merge origin/master
- Merge origin/master into perf/586-static-closures

# Conflicts:
#	benchmarks/ir-snapshots/compare__csvparse__csvparse.txt
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
#	benchmarks/ir-snapshots/cse_field_reads.txt
#	benchmarks/ir-snapshots/micro_record_eq.txt
#	benchmarks/ir-snapshots/record_array_scan.txt
- Merge origin/master into perf/586-static-closures

# Conflicts:
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__binarytrees__binarytrees.txt
#	benchmarks/ir-snapshots/compare__closures__closures.txt
#	benchmarks/ir-snapshots/compare__interp__interp.txt
#	benchmarks/ir-snapshots/compare__nbody__nbody.txt
#	benchmarks/ir-snapshots/compare__records__records.txt
#	benchmarks/ir-snapshots/micro_anon_layout_spec.txt
#	benchmarks/ir-snapshots/micro_array_push_index.txt
#	benchmarks/ir-snapshots/micro_closure_record_arg.txt
#	benchmarks/ir-snapshots/micro_closure_record_ret.txt
#	benchmarks/ir-snapshots/micro_match_nullable.txt
#	benchmarks/ir-snapshots/micro_record_eq.txt
#	benchmarks/ir-snapshots/micro_sealed_array_passthrough.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/micro_sum_array_read.txt
#	benchmarks/ir-snapshots/micro_sum_field_array.txt
#	benchmarks/ir-snapshots/micro_sum_nullable_record.txt
#	benchmarks/ir-snapshots/micro_sum_tree_build.txt
#	benchmarks/ir-snapshots/micro_sum_unnarrowed_read.txt
#	benchmarks/ir-snapshots/micro_sum_var_chain.txt
#	benchmarks/ir-snapshots/micro_sum_variant_self_alias.txt
#	benchmarks/ir-snapshots/micro_tailrec_walk.txt
#	benchmarks/ir-snapshots/object_equality.txt
#	benchmarks/ir-snapshots/record_array_scan.txt
#	benchmarks/ir-snapshots/record_nullable_fields.txt
#	benchmarks/ir-snapshots/sum_nullable_child.txt
#	benchmarks/ir-snapshots/sum_nullable_param.txt
- Merge origin/master into perf/586-static-closures

# Conflicts:
#	benchmarks/ir-snapshots/async_await.txt
#	benchmarks/ir-snapshots/compare__analytics__analytics.txt
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
#	benchmarks/ir-snapshots/compare__optres__optres.txt
#	benchmarks/ir-snapshots/compare__parallel__parallel.txt
#	benchmarks/ir-snapshots/cse_field_reads.txt
#	benchmarks/ir-snapshots/micro_anon_layout_spec.txt
#	benchmarks/ir-snapshots/micro_fromjson_map.txt
#	benchmarks/ir-snapshots/micro_is_error.txt
#	benchmarks/ir-snapshots/micro_map_rmw.txt
#	benchmarks/ir-snapshots/micro_sortby_minby.txt
#	benchmarks/ir-snapshots/parallel_speedup.txt
#	benchmarks/ir-snapshots/thread_pool.txt
- Merge remote branch
- Merge remote-tracking branch 'origin/master' into perf/586-static-closures
- Merge pull request #733 from Lin-Language/perf/586-static-closures

perf: static immortal closures and raw scalar returns for anonymous closures
- Merge pull request #753 from Lin-Language/fix/sumtype-shared-field

fix: read a field shared by sum variants through the node tag
- Merge origin/master into fix/flat-array-interp-leak

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #756 from Lin-Language/fix/flat-array-interp-leak

fix: release the tagged copy built when stringifying a flat scalar array
- Merge pull request #770 from Lin-Language/fix/ci-asan-skip-dead-record-test

ci: skip the dead-record-allocation shape test under ASan
- Merge pull request #772 from Lin-Language/fix/stale-sanitizer-runtime

fix(test): stamp the ASan runtime; rebuild stale sanitizer runtimes in the harness
- Merge pull request #773 from Lin-Language/fix/json-array-elem-box-leak

fix: release the element box tagged_to_json takes from an array
- Merge pull request #782 from Lin-Language/test/rebank-master-2329

test: re-bank micro_const_table IR snapshot
- Merge pull request #779 from Lin-Language/fix/net-test-fixed-ports

test: make the std/net set-nonblocking test independent of fixed ports
- Merge remote-tracking branch 'origin/master' into fix/758-main-kept-generic-originals
- Merge pull request #776 from Lin-Language/fix/758-main-kept-generic-originals

fix: specialise concrete calls in main-module generic originals kept after the fixpoint
- Origin/master into fix/frozen-closure-uaf
- Merge pull request #747 from Lin-Language/fix/frozen-closure-uaf

fix: seal closures held in a frozen graph
- Merge origin/master into fix/682-648-sum-layout

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge origin/master into fix/682-648-sum-layout

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge origin/master into fix/682-648-sum-layout

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge pull request #750 from Lin-Language/fix/682-648-sum-layout

test: pin int-literal-union sum field layout
- Merge origin/master into fix/659-anyval-sum-record-field

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #757 from Lin-Language/fix/659-anyval-sum-record-field

fix: stop leaking the sealed record projected from an AnyVal into a sum variant field
- Merge origin/master into perf/603-rmw-fuse

# Conflicts:
#	benchmarks/ir-snapshots/compare__hashjoin__hashjoin.txt
#	benchmarks/ir-snapshots/compare__knucleotide__knucleotide.txt
#	benchmarks/ir-snapshots/micro_map_rmw.txt
- Merge pull request #755 from Lin-Language/perf/603-rmw-fuse

perf: fuse get-then-set on plain String keys into one map probe
- Merge remote-tracking branch 'origin/master' into fix/778-boxed-original-fused-chain
- Merge remote-tracking branch 'origin/master' into fix/778-boxed-original-fused-chain
- Merge pull request #784 from Lin-Language/fix/778-boxed-original-fused-chain

fix: kept generic originals specialise nested concrete call chains
- Rc_insert is the sole RC owner (experiment: the lowerer emits no RC)
- Merge origin/master into stage 9 items 8-9
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747

# Conflicts:
#	crates/lin-codegen/src/codegen/rc.rs
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747

# Conflicts:
#	benchmarks/ir-snapshots/cse_field_reads.txt
#	crates/lin/tests/integration.rs
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747

# Conflicts:
#	benchmarks/ir-snapshots/compare__optres__optres.txt
#	benchmarks/ir-snapshots/micro_is_error.txt
- Merge remote-tracking branch 'origin/master' into worktree-agent-a409d466ece3fc747

# Conflicts:
#	benchmarks/ir-snapshots/compare__dijkstra__dijkstra.txt
#	benchmarks/ir-snapshots/cse_field_reads.txt
#	benchmarks/ir-snapshots/micro_is_error.txt
#	benchmarks/ir-snapshots/micro_sum_tree_build.txt
#	benchmarks/ir-snapshots/shared_lock.txt
#	benchmarks/ir-snapshots/worker_roundtrip.txt
- Merge pull request #726 from Lin-Language/worktree-agent-a409d466ece3fc747

refactor(ir)!: delete the lowerer's RC; rc_insert is the sole RC owner (stage 9 items 8-9, #723)
- Merge origin/master into perf/592-sum-tagged-fields

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge origin/master into perf/592-sum-tagged-fields

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge origin/master into perf/592-sum-tagged-fields

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge branch 'perf/592-sum-tagged-fields' of github.com:Lin-Language/Lin into perf/592-sum-tagged-fields
- Merge origin/master into perf/592-sum-tagged-fields
- Merge pull request #738 from Lin-Language/perf/592-sum-tagged-fields

perf: allow tagged-slot fields in packed sum variants
- Merge origin/master into fix/leakcount-immortal-cache

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge origin/master into fix/leakcount-immortal-cache

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge origin/master into fix/leakcount-immortal-cache

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #768 from Lin-Language/fix/leakcount-immortal-cache

fix: exclude the immortal small-int string cache from leak counts
- Merge pull request #791 from Lin-Language/fix/738-sum-field-read-rc

fix: move #738's sum field-read clone into rc_insert
- Merge pull request #792 from Lin-Language/fix/592-tagged-read-owned

fix: un-narrowed tagged sum reads no longer emit lowerer RC (post-#726)
- Merge remote-tracking branch 'origin/master' into perf/595-range-source
- Merge origin/master into fix/774-sealed-array-sum-field
- Merge origin/master into fix/774-sealed-array-sum-field
- Merge pull request #777 from Lin-Language/fix/774-sealed-array-sum-field

fix: project an AnyVal into a sealed-array sum variant field and release the projection
- Merge pull request #790 from Lin-Language/fix/union-array-or-map-int-index

fix: index-assign into an array-or-int-map union dispatches on the runtime tag
- Merge origin/master into perf/595-range-source
- Merge pull request #793 from Lin-Language/perf/595-range-source

perf: count over range sources in reduce; preallocate map output
- Merge remote-tracking branch 'origin/master' into perf/589-dps-records
- Merge branch 'master' into perf/603-rmw-fuse-int2
- Merge pull request #787 from Lin-Language/perf/603-rmw-fuse-int2

perf: fuse get-then-set on integer keys into one map probe
- Merge branch 'master' of github.com:Lin-Language/Lin into perf/589-dps-records
- Merge branch 'master' into perf/605-move-into-stores
- Merge pull request #794 from Lin-Language/perf/605-move-into-stores

perf: move last-use field values into packed-record literals
- Merge pull request #796 from Lin-Language/fix/439-landing-pads

fix: release frame-owned values when a runtime fault unwinds to an async boundary
- Merge pull request #802 from Lin-Language/fix/asan-skip-optimisation-test

test: skip the dead-record-allocation check under a sanitizer build
- Merge remote-tracking branch 'origin/master' into perf/692-lowerer-sum-literal
- Merge remote-tracking branch 'origin/master' into perf/692-lowerer-sum-literal
- Merge remote-tracking branch 'origin/master' into perf/692-lowerer-sum-literal
- Merge pull request #795 from Lin-Language/perf/692-lowerer-sum-literal

perf: build a sum literal assigned to a var or returned for a sum accumulator directly as a packed node (#692)
- Merge pull request #804 from Lin-Language/fix/break-cycles-in-cycle-tests

test: break the reference cycles the cycle tests build
- Merge remote-tracking branch 'origin/master' into perf/589-dps-records

# Conflicts:
#	crates/lin/tests/integration_topics/records.rs
- Merge origin/master into fix/760-sum-into-map

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge origin/master into perf/array-elem-drop

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #798 from Lin-Language/perf/array-elem-drop

perf: generated element-drop loops for record arrays
- Merge remote-tracking branch 'origin/master' into fix/699-sum-field-write
- Merge remote-tracking branch 'origin/master' into fix/699-sum-field-write
- Merge pull request #803 from Lin-Language/fix/699-sum-field-write

feat: field writes on a sum-typed value narrowed to one variant (#699)
- Merge origin/master into fix/653-sum-index-fresh

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #799 from Lin-Language/fix/653-sum-index-fresh

fix: treat a sum read out of a boxed-map record as a fresh node
- Merge remote-tracking branch 'origin/master' into perf/607-subunion-alias
- Merge remote-tracking branch 'origin/master' into perf/607-subunion-alias
- Merge pull request #805 from Lin-Language/perf/607-subunion-alias

perf: a recursive sub-union shares its parent sum's node layout, so narrowing to it is an alias
- Merge origin/master into fix/760-sum-into-map

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #800 from Lin-Language/fix/760-sum-into-map

fix: a sum node stored into a map stays owned by the caller
- Merge pull request #808 from Lin-Language/fix/439-followup

fix: gate unwind cleanup on reachable spawns and widen the nounwind list
- Merge pull request #812 from Lin-Language/fix/nullable-children-narrowed-variant

fix: a variant-narrowed local passes to a sum parameter as the same node
- Merge remote-tracking branch 'origin/master' into perf/nested-union-record-field
- Merge origin/master into fix/660-map-narrowing

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge origin/master into fix/660-map-narrowing

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge origin/master into fix/660-map-narrowing

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #801 from Lin-Language/fix/660-map-narrowing

fix: a map narrowed out of a nullable box is always a +1 reference
- Merge remote-tracking branch 'origin/master' into perf/605-push-moves
- Merge pull request #814 from Lin-Language/perf/605-push-moves

perf: push of a last-use packed record takes over the reference
- Merge pull request #818 from Lin-Language/perf/601-typed-eq-v2

perf: compare same-layout packed records in place in lin_tagged_eq
- Merge origin/master into fix/leaks-anyval-set-and-await

# Conflicts:
#	crates/lin/tests/integration_topics/rc_leaks.rs
- Merge pull request #816 from Lin-Language/fix/leaks-anyval-set-and-await

fix: release the value of a keyed store into a non-object AnyVal
- Merge branch 'master' into perf/nested-union-record-field
- Merge pull request #815 from Lin-Language/perf/nested-union-record-field

perf: keep nullable and record-field sum children packed when a sealed record is materialized (#692)
- Merge pull request #819 from Lin-Language/fix/817-async-thunk-nested-var

fix: an async thunk cannot reach a module-level var through a nested lambda
- Merge pull request #820 from Lin-Language/fix/811-unwind-scalar-box

fix: release the boxed scalar operand of a dynamic operation when a fault unwinds
- Merge pull request #821 from Lin-Language/perf/unions-594-r

perf: fused string-discriminant object test and narrow-rebox cancellation for T | Error
- Merge remote-tracking branch 'origin/master' into perf/589-dps-records

# Conflicts:
#	benchmarks/ir-snapshots/compare__closures__closures.txt
#	benchmarks/ir-snapshots/compare__interp__interp.txt
#	crates/lin/tests/integration_topics/records.rs
#	docs/PERFORMANCE.md
- Merge pull request #824 from Lin-Language/perf/string-length-ascii

perf: faster lin_string_length on strings without a cached ASCII state
- Bank micro_sum_array_set snapshot
- Merge origin/master into perf/591-remaining
- Merge pull request #823 from Lin-Language/perf/591-remaining

perf: assigning a sum node into a sum array stores the node in a keep-packed box
- Anonymous String-returning closures return the raw string
- Merge remote-tracking branch 'origin/master' into perf/586-string-return
- Merge pull request #825 from Lin-Language/perf/586-string-return

perf: anonymous String-returning closures return the owned string
- Merge pull request #783 from Lin-Language/fix/flaky-worker-leak-tests

fix: make worker leak-count tests independent of thread timing
- Merge remote-tracking branch 'origin/master' into fix/809-captured-sum-match
- Merge remote-tracking branch 'origin/master' into fix/809-captured-sum-match
- Merge pull request #822 from Lin-Language/fix/809-captured-sum-match

fix: rc_insert ICE on match over a captured-cell sum var with a nullable child (#809)
- Merge remote-tracking branch 'origin/master' into work/785
- Merge remote-tracking branch 'origin/master' into work/785
- Merge pull request #785 from Lin-Language/fix/lin-test-bins-sweep-race

fix: publish lin test run directories only once locked
- Merge pull request #828 from Lin-Language/fix/811-tracked-scalar-boxes

fix: track scalar boxes in the exact model so unwind cleanup covers every live one
- Merge pull request #829 from Lin-Language/fix/813-int-keyed-sum-map

fix: a sum value stored into an integer-keyed map is materialised like a string-keyed store
- Merge remote-tracking branch 'origin/master' into perf/589-dps-records
- #736/#737 fixes
- Iterator push + narrowed capture
- Merge remote-tracking branch 'origin/master' into worktree-agent-ab00ef7ce4081800a
- Merge remote-tracking branch 'origin/master' into worktree-agent-ab00ef7ce4081800a
- Merge origin/master
- Merge origin/master (stage 9)
- Merge remote-tracking branch 'origin/master' into worktree-agent-ab00ef7ce4081800a
- Merge remote-tracking branch 'origin/master' into worktree-agent-ab00ef7ce4081800a
- Merge origin/master
- Merge pull request #786 from Lin-Language/worktree-agent-ab00ef7ce4081800a

fix: P|Error match segfault, async access to shared globals, nested sum literals and recursive-field iteration (#736, #737)
- Merge branch 'master' into perf/589-dps-records
- Merge pull request #830 from Lin-Language/perf/sumnode-drop

perf: share one descriptor between the two spellings of a recursive sum
- Merge branch 'master' into perf/589-dps-records
- Merge remote-tracking branch 'origin/master' into bot/832

# Conflicts:
#	crates/lin/tests/integration_topics/sums.rs
- Merge pull request #832 from Lin-Language/perf/bytecode-profile

perf: inline keep-packed sum element retain; drop unused boxed match results
- Merge branch 'master' into perf/589-dps-records
- Merge pull request #806 from Lin-Language/perf/589-dps-records

perf: build fresh heap-field records into caller-provided stack storage
- Merge origin/master into fix/673-shared-rc-flavour
- Merge remote-tracking branch 'origin/master' into fix/673-shared-rc-flavour
- Merge origin/master into fix/673-shared-rc-flavour
- Merge pull request #797 from Lin-Language/fix/673-shared-rc-flavour

fix: atomic refcounts for values reachable from module globals, in a runtime flavour linked only into thread-spawning programs
- Merge pull request #833 from Lin-Language/fix/shared-runtime-scripts

fix: build the shared-refcount runtime in benchmark and dev scripts
- Merge pull request #835 from Lin-Language/fix/811-cell-unwind

fix: release the cells a frame still owns when a fault unwinds through it
- Merge remote-tracking branch 'origin/master' into fix/exact-precision-batch
- Merge remote-tracking branch 'origin/master' into fix/exact-precision-batch
- Merge pull request #834 from Lin-Language/fix/exact-precision-batch

fix(rc_exact): remove the exact verifier's false findings; the exact baseline is empty
- Merge pull request #839 from Lin-Language/perf/no-avx512-knob

feat: LIN_NO_AVX512 builds a valgrind-decodable optimised binary
- Merge remote-tracking branch 'origin/master' into perf/interp-scan
- Merge pull request #837 from Lin-Language/perf/interp-scan

perf: share the immortal one-character string for one-byte ASCII slices
- Merge origin/master into fix/508-verify-instantiations
- Merge remote-tracking branch 'origin/master' into work/729
- Merge remote-tracking branch 'origin/master' into fix/831-bounds-elide-escaping-fns
- Merge remote-tracking branch 'origin/master' into fix/rc-insert-truthiness-coerce
- Merge pull request #841 from Lin-Language/fix/rc-insert-truthiness-coerce

fix(check)!: reject non-Boolean operands of && and ||
- Merge pull request #838 from Lin-Language/perf/seal-combinators-pr

perf: specialise sortBy/minBy/maxBy/partition natively over sealed record arrays
- Merge pull request #842 from Lin-Language/refactor/anyval-pr3

refactor: type AnyVal sites in stdlib tests, examples and benchmarks
- Merge remote-tracking branch 'origin/master' into perf/sumnode-inline-read
- Merge pull request #849 from Lin-Language/perf/sumnode-inline-read

perf: read a keep-packed sum element inline
- Scalar-or-object pair representation (flat_box) with pair ABI, codegen and rc_insert tracking
- Borrowed pair/box conversion at calls, keep pair CloneBox in rc_elide, pair ABI test
- Merge remote-tracking branch 'origin/master' into perf/unions-594-s2
- Merge pull request #850 from Lin-Language/perf/unions-594-s2

perf: register-resident Int64 | Error pair (scalar-or-object union)
- Merge remote-tracking branch 'origin/master' into fix/831-bounds-elide-escaping-fns
- Merge pull request #851 from Lin-Language/fix/831-bounds-elide-escaping-fns

fix: a function whose value escapes keeps its bounds checks (closes #831)
- Merge pull request #853 from Lin-Language/test/rebank-drops-after-851

test: re-bank IR snapshot drops after #851
- Merge origin/master
- Merge pull request #845 from Lin-Language/fix/flat-float-array-eq

fix(runtime): define flat Float32/Float64 array equality
- Merge remote-tracking branch 'origin/master' into fix/508-verify-instantiations
- Merge remote-tracking branch 'origin/master' into fix/generic-first-class-gaps
- Merge remote-tracking branch 'origin/master' into fix/generic-first-class-gaps
- Merge remote-tracking branch 'origin/master' into fix/generic-first-class-gaps
- Merge remote-tracking branch 'origin/master' into fix/generic-first-class-gaps
- Merge origin/master into fix/826-sum-into-anyval-array
- Merge origin/master into fix/826-sum-into-anyval-array
- Merge remote-tracking branch 'origin/master' into fix/826-sum-into-anyval-array
- Merge remote-tracking branch 'origin/master' into fix/836-global-var-reassign-in-for
- Merge remote-tracking branch 'origin/master' into fix/836-global-var-reassign-in-for
- Merge pull request #852 from Lin-Language/fix/836-global-var-reassign-in-for

fix: keep a borrowed read of a module var alive across a loop that reassigns it
- Merge origin/master
- Merge remote-tracking branch 'origin/master' into fix/tuple-eq
- Merge pull request #847 from Lin-Language/fix/tuple-eq

fix(codegen): compare tuples element by element
- Merge remote-tracking branch 'origin/master' into fix/check-generic-arg-inference
- Merge pull request #843 from Lin-Language/fix/check-generic-arg-inference

fix(check): check a later literal argument against the type parameter an earlier one bound
- Merge branch 'master' into fix/826-sum-into-anyval-array
- Merge pull request #855 from Lin-Language/fix/846-lambda-nullable-fn

fix(check): a function literal bound to a union-typed val is a value of the union (#846)
- Merge branch 'master' into fix/826-sum-into-anyval-array
- Merge pull request #854 from Lin-Language/fix/826-sum-into-anyval-array

fix(ir): box a sum value assigned into an element of an AnyVal or union array
- Merge pull request #858 from Lin-Language/fix/856-shared-rc-atomic-peek

fix(runtime): atomic peek of shared refcount words (#856)
- Merge pull request #859 from Lin-Language/fix/macos-leakcount-tests

test: leak-count tests skip without the runtime unless it is required
- Merge origin/master into fix/generic-first-class-gaps

# Conflicts:
#	crates/lin/tests/integration_topics/generics.rs
- Merge origin/master into fix/840-number-branch-join

# Conflicts:
#	crates/lin/tests/integration_topics/generics.rs
- Merge pull request #857 from Lin-Language/fix/840-number-branch-join

fix: a Number var joined with a numeric literal keeps the instantiated family (#840)
- Merge origin/master into fix/generic-first-class-gaps

# Conflicts:
#	crates/lin/tests/integration_topics/generics.rs
- Merge pull request #844 from Lin-Language/fix/generic-first-class-gaps

fix: instantiate generic function values at their context's type; make check agree with build for uninferable generics
- Merge remote-tracking branch 'origin/master' into fix/508-verify-instantiations
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge fix/857-number-join-narrow-literal
- Merge branch 'master' into fix/508-verify-instantiations
- Merge branch 'master' into fix/508-verify-instantiations
- Merge branch 'master' into fix/508-verify-instantiations
- Merge remote-tracking branch 'origin/fix/508-verify-instantiations' into fix/508-verify-instantiations
- Merge pull request #862 from Lin-Language/fix/857-number-join-narrow-literal

fix(check): a Number var joined with a numeric literal resolves per instantiation like the concrete join (#860)
- Merge branch 'master' into fix/508-verify-instantiations
- Merge remote-tracking branch 'origin/fix/508-verify-instantiations' into fix/508-verify-instantiations
- Merge pull request #729 from Lin-Language/fix/508-verify-instantiations

fix(check): verify generic instantiations against concrete params (#508)
- Merge remote-tracking branch 'origin/master' into perf/bytecode-dispatch
- Merge pull request #863 from Lin-Language/perf/bytecode-dispatch

perf(codegen): keep module vars in registers across loops that only call the runtime
- Merge pull request #867 from Lin-Language/perf/map-set-string-fast-path

perf(runtime): faster CSV record loading (string map fast path, memcpy byte chunks)
- Merge remote-tracking branch 'origin/master' into feat/anyval-isobject-generic
- Merge branch 'master' into feat/anyval-isobject-generic
- Merge remote-tracking branch 'origin/feat/anyval-isobject-generic'
- Merge branch 'master' into feat/anyval-isobject-generic
- Merge pull request #864 from Lin-Language/feat/anyval-isobject-generic

feat(stdlib)!: isError, isOk and isNull are generic <T>(x: T): Boolean
- Type std/test's Asserter, expect and toBe with generics
- Sweep std/test callers for the typed matchers
- Merge remote-tracking branch 'origin/master' into feat/typed-test-matchers
- Merge remote-tracking branch 'origin/master' into feat/typed-test-matchers-2
- Merge remote-tracking branch 'origin/master' into feat/typed-test-matchers-2
- Merge branch 'master' into feat/typed-test-matchers-2
- Merge remote-tracking branch 'origin/feat/typed-test-matchers-2'
- Merge pull request #866 from Lin-Language/feat/typed-test-matchers-2

feat(stdlib)!: type expect/toBe by the value under test
- Merge pull request #868 from Lin-Language/perf/strbuf-push-i64

perf(runtime): lin_strbuf_push_i64 writes digits directly
- Merge remote-tracking branch 'origin/master' into perf/direct-call-local-fn
- Merge pull request #869 from Lin-Language/perf/direct-call-local-fn

perf(lower): call a capture-free local function by name directly
- Build and run the RAPTOR Lin column with the release compiler and runtime
- Merge pull request #870 from Lin-Language/fix/raptor-bench-release

bench: run the RAPTOR Lin column with a release compiler and runtime
- Merge remote-tracking branch 'origin/master' into test/incidental-anyval-2
- Merge pull request #871 from Lin-Language/fix/861-verifier-shapes

fix(verify): model the shapes the instantiation verifier skipped (#861)
- Merge pull request #872 from Lin-Language/fix/865-await-nested-promise

fix(check): await of a nested promise is typed as the inner value (#865)
- Merge remote-tracking branch 'origin/master' into test/incidental-anyval-2
- Merge pull request #873 from Lin-Language/test/incidental-anyval-2

test: replace incidental AnyVal in integration test programs (batch 1)
- Merge pull request #874 from Lin-Language/fix/541-rigid-escape

fix(check): a rigid type parameter returned by a lambda no longer escapes into a concrete type (#541)
- Merge pull request #875 from Lin-Language/fix/709-sum-array-pattern

fix(lower): sum values in array patterns, rest arms and val destructuring (#709)
- Merge remote-tracking branch 'origin/master' into fix/728-anon-spec-closures
- Merge pull request #876 from Lin-Language/fix/728-anon-spec-closures

fix(mono): closures escaping an anon-record specialisation through a var or a returned closure keep the argument layout (#728)
- Merge remote-tracking branch 'origin/master' into fix/701-recursive-alias-array
- Merge pull request #877 from Lin-Language/fix/701-recursive-alias-array

fix(lower): a recursive record array assigned to a same-shape alias is converted, not copied (#701)
- Merge pull request #160 from Lin-Language/release/next

chore: release v2.0.0

### Performance

- Represent `S | Null` sums as a raw nullable *SumNode (#87 stage 1)
- Restore CSE of scalar-nullable map reads; add 2026-12-02 perf audit and micro-benchmarks
- Nullable sum children as inline *SumNode slots (#87 stage 2)
- Linear sum-list build via tail call/reduce; faster fromJson map values
- Unbox nullable record fields, variant self-aliases and un-narrowed reads in sums (#87 stage 3)
- Bound-recursive release of sealed/sum children, iterative only beyond depth 64
- Avoid boxed iterator in lin_string_split
- Align all emitted functions to 64 bytes so benchmark timings do not depend on runtime layout (#321)
- Align non-fallthrough blocks to 64 bytes so loop position is independent of preceding code in the function
- **runtime**: ASCII fast path for charAt/charCode
- **runtime**: Drop the Mutex-guarded small-string freelist
- **runtime**: Call mi_malloc/mi_zalloc directly for <=8-byte-aligned layouts
- **runtime**: Split lin_array_release / lin_map_release into leaf fast path + out-of-line drop
- **runtime**: Zero sealed/sumnode blocks via alloc_zeroed instead of alloc + memset
- **codegen**: Give lin_get_tag / lin_unbox_* a module-local inlinable body
- Try the literal-typed callback check only for bodies with a literal tail
- **runtime**: Intern ASCII charAt/at strings; split lin_tagged_release/clone fast paths
- **runtime**: Scalar worker replies and cached-box messages cross threads without a copy
- **rc**: Model an Iterator-typed array box as an alias box in rc_insert (range fills)
- **bench**: Type the RAPTOR loader's CSV rows instead of AnyVal
- **ir**: Rc_insert owns the scalar-other FreeBoxShellIfDistinct shell hand-off
- **rc**: Model SealedArrayBox conversions in rc_insert and rc_exact (fresh +1, or a pinned pass-through for an AnyVal[] target)
- **rc**: A sealed array passed through as AnyVal[] is an alias class (no RC pair); docs, test fixture, micro
- **ir**: A record round trip of a union parameter is not a return alias (unpoisons indirect calls)
- **ir**: Rc_insert models a null literal flowing into a phi as an immortal class (phi of a non-class value)
- **ir**: Rc_insert models fresh record / sum projections, retaining clones, union identities and boxed arithmetic (the phi and conversion groups)
- **ir**: Rc_insert drops dead temps, reads unions through copy groups and models quiet union views, scalar if-distinct releases and union map stores
- **ir**: FromJson returns a fresh box, worker borrows its closures, freeze is modelled; rc_exact checks a callee returns an owned box
- **runtime**: Pack runtime-built records straight from field values, skipping the map
- A Float32 target tests TAG_FLOAT32 inline at the checked AnyVal unbox (ADR-143)
- Skip the checked AnyVal unbox in a match arm the is-test already proved; bank IR snapshots (ADR-143)
- Inline string compares against literals and mark lin_string_eq read-only
- Pass the static heap descriptor to record-array allocation
- Typed minBy/maxBy fold, key-array + index-permutation sortBy with alloc-free key compare
- Bank IR snapshot for micro_sortby_minby
- Box same-layout records by pointer across the closure ABI
- Bind records by pointer in closure partial application; tests vs direct calls
- **runtime**: Inline LinMap capacity check with cold slow path
- Devirtualise named no-capture callbacks for any generic higher-order function
- Clone non-generic higher-order functions per known callback and lift capture-free lambdas
- Bound lambda-keyed callback specs, keep find/some/every devirt, fix cross-module body analysis and tail calls
- Run the monomorphizer for modules defining callback-taking functions
- Separate allowance for named-callback specs, drop the dead callback argument, guard lifted lambda bodies
- Keep combinator lambdas inline, skip partial apps, restrict devirt callees to function literals, cap callback clone size
- Resolve overloaded imports by symbol, lift lambdas only for repeatedly called callbacks
- Share lifted lambda specs by lambda identity and guard dropped callback arguments
- **runtime**: Zero-copy sum array element read, TAG_SUMNODE in fromJson validation
- **codegen**: Store sum array elements keep-packed and read them without a box
- **codegen,runtime**: By-name field read and write on sum nodes, boxed sum pushes, cheaper AnyVal reads
- **codegen**: Describe recursive sum-child variants for by-name field access; document sum aliasing
- Share the string hash word between runtime and literal emitter via lin-common
- Cache the ASCII state in the string hash word for O(1) charCode/at/length/slice
- Amortise the ASCII-state hash (ski-rental), atomic word access, doc fixes
- Track several strings in the ASCII scan-debt table; correct docs; re-bank micro_string_index snapshot
- Inline flat-array push for statically flat scalar arrays
- Bank IR snapshots for typed scalar push
- Guard inline push on non-null array and exact width; extend tests
- Re-bank IR snapshots after rebase
- Re-bank IR snapshots after rebase
- Compare pattern literal constraints inline instead of boxing the literal
- Only skip boxing a literal when every compare partner is a plain boxed union
- SortBy orders its key array with a runtime index sort (no per-comparison closure call)
- Typed reverse body; record-array slice/copy tests
- Counted retains, desc-content match, packed-array slice and capacity guard for record-array copies
- Store concrete scalars, strings, arrays and maps into tagged slots inline
- Test real heap tags before releasing an overwritten tagged-slot payload
- Project a sealed variant record into a sum node without materializing its sum-typed fields
- Keep a sum child packed only into the sum's own recursive slot; add sharing, materialization and allocation-bound tests
- Typed structural equality for records, sums, record arrays and union-vs-literal
- Typed entry point for closures over scalar and string signatures
- Open-code array length as a TBAA-tagged header load
- Bank IR snapshots for inline array length
- **codegen**: Inline the array case of an AnyVal integer index
- **codegen**: Lin_anyval_expect cannot clobber the module's memory
- Generate per-type drop functions for sum nodes and tests for generated drops
- Typed sum/product overloads and a direct-compare sortBy permutation for uniform numeric keys
- Emit read-only empty array literals as an immortal constant
- Tie the constant empty-array header to the runtime layout and simplify its analysis
- Keep i64 sort keys, decoding through the shared sort_num helper
- Allocate records and sum nodes through a raw LLVM-visible allocator with an inline header and no zeroing
- Format scalar interpolation parts straight into the built string
- Size integer interpolation parts by digit count and write them in place
- Word-at-a-time string hash, scalar map set fast paths, stack-slot int get, folded-multiply int hash
- Stop zeroing map slot tables
- Inline literal/pointer-equal key check in the inline string map get
- Emit read-only constant scalar tables as immortal rodata
- Key constant array globals by their exact bytes and write elements in native byte order
- Static immortal closures for capture-less function values and raw scalar returns for anonymous closure bodies
- Allocate a capturing closure and its env as one block
- Fuse get-then-set on plain String keys into one probe (lin_map_upsert_slot)
- Admit tagged-slot fields in packed sum variants
- Build fresh heap-field records into caller-provided stack storage (destination passing)
- Count over range sources in reduce and preallocate map output; re-bank snapshots
- Fuse get-then-set on integer keys (lin_map_upsert_slot_int)
- A packed-record literal takes over last-use pointer field values instead of retaining them
- Build a sum literal assigned to a sum-typed var, or returned for a sum accumulator, directly as a packed node (#692)
- Restrict the sum return type to variant-record bodies; derive the LocalSet slot type from the storing branch; tighten the allocation test
- Keep a nullable or record-field sum child packed when a sealed record is materialized (#692)
- Array element drop loops generated per record layout, called through the array header
- A recursive sub-union shares its parent sum's node layout, so narrowing to it is an alias
- Push of a last-use packed record into a packed record array takes over the reference
- Compare two same-layout packed records in place in lin_tagged_eq
- Fold string discriminants and the object-tag guard into the object pattern test
- Cancel narrow-then-rebox of a union member into a union
- Restrict narrow-rebox cancellation to scalar, string and unsealed-object unions
- Lin_string_length checks ASCII a word at a time and counts codepoints eight bytes per step
- Assigning a sum node into a sum array stores the node in a keep-packed box
- An anonymous closure declared to return String returns the owned string instead of a boxed result
- Narrow a sum node to a record by copying only its own fields; benchmark matches directly on the var (#809)
- Give a record field typed as a recursive sum the sum's own descriptor
- Retain a keep-packed sum element inline instead of through lin_rc_retain
- Delete the unused boxed-union result of a statement-position match or if
- Share the immortal one-character string for one-byte ASCII slices and skip zeroing slice storage
- Read a keep-packed sum element inline instead of through lin_array_get_sumnode
- Specialise sortBy, minBy, maxBy and partition natively over sealed record arrays
- **codegen**: Module vars are internal globals and main is norecurse so LLVM localises vars only main touches
- **runtime**: String values take the lin_map_set fast path; a CSV row map starts committed to strings; byte chunks are copied with memcpy
- **lower**: A capture-free local function val is called directly by name, with its declared return
- **runtime**: Lin_strbuf_push_i64 writes digits directly instead of through core::fmt

### Refactor

- Delete columnar (0xFC) and compile-time inline (0xFE) record arrays
- One type classification (lin_check::classify) replaces the hand-written class predicates
- Declared-repr checker; closure tail calls map to user params (stage 4)
- Named conversion table in the lowerer (stage 5, step 1)
- Conversion table states ownership; codegen consults it (stage 5, step 2); fix sum re-projection leak
- Repr-aware conversion list drives codegen; own Fresh conversion results (fixes 4 leaks) (stage 5c)
- One record-slot classifier (Codegen::field_slot) drives descriptor kinds, slot sizes and field dispatch (stage 8a)
- **stdlib**: Std/test discriminates results with match ... is again (#454 follow-up)
- **stdlib**: Type the AnyVal group (a) sites
- **stdlib**: Type the fixed-shape runtime FFI returns (AnyVal group c)
- **stdlib**: Build regex Match and fs FileStat in the caller's sealed layout (ADR-139)
- **stdlib**: Runtime builds http/url/net/process records in the caller's sealed layout (ADR-139)
- **ir**: Settle flat-nullable representation before ownership
- **rc**: Keep the raw named-nullable clause of is_tracked_temp separate
- **ir**: Compute fresh box merges once per function and check the guarded value is not one of them
- Share the build-parts kinds via lin-common and declare build_parts in RuntimeFns
- **ir**: Delete the lowerer's ownership registry and RC helpers (stage 9 item 8)
- Codegen selects the owned record-array push through the shared predicate
- Type AnyVal sites in stdlib tests, examples and benchmarks
## [1.3.0](https://github.com/Lin-Language/Lin/compare/v1.2.1...v1.3.0) - 2026-12-02

### Bug Fixes

- **lsp**: Offer and auto-import std/test matchers/runners in dot completion
- **lsp**: Treat an inference-var call receiver as dynamic for std/test matchers
- **lsp**: Signature help for dot calls, stdlib/imported callees and overloads
- **lsp**: Type dot receivers by AST node and confine std/test dot items to tests
- Surface raw linker output via LIN_LINK_VERBOSE; stop stripping bundled lld
- **check**: Bind T from annotation-hinted empty [] receivers; direct tuple literal args
- **check**: Make callback-annotation hints speculative and sibling-deferring
- **check**: Let callback-annotation hints yield to siblings; document seed typing
- **check**: Retype width-mismatched [] args and split resolved unions
- **vscode**: Address review of inlay-hint hover/toggles
- **lsp**: Signature help review follow-ups
- **lsp**: Type signature-help dot receivers via the per-node expr_types record (#19)
- **parse**: Reject bare match arms instead of treating them as else
- **codegen,check**: Dispatch integer index on AnyVal by runtime tag; reject string-pattern destructure of int-keyed map
- **check**: Computed-key maps — key-kind agreement, source-order entries, unsigned keys
- **check**: Range-check int-literal map keys; sound spread value types; annotate-or-error for unknown spreads
- **check**: Computed-key maps — union map variants, nullable spreads, unsigned key display, runtime key-kind merge
- **check**: Computed-key maps — spread fitting under expected maps, runtime key-kind faults, unsigned key boxing
- **check**: Map spreads must already match V exactly — no silent widening through verbatim merges
- **check**: Anonymous record spreads are open; map-variant union route only beside Null
- **codegen,check**: Harden AnyVal int index and int-map destructure check
- **codegen**: Materialize sealed-record spread sources before lin_map_merge
- **check**: Reject implicit AnyVal -> concrete coercion inside maps and arrays
- **check**: AnyVal container guard unfolds unions/aliases and covers fixed arrays and record fields
- **check**: Keep generic map keys invariant and restrict record admission
- **check**: Resolve the record gate by binding and key overload names on any shared name
- **check**: Defer empty {} map seeding and disambiguate specs only on collision
- **check**: Reject non-key K bound beside an empty {} map and allow partial application
- **parse**: Quote source text in bare-arm hints, add Name/when hints, report inline bare arms
- **parse**: Attach source in LSP/format/interpolation parsers; tighten Name and guard hints
- **codegen,check**: Own both arms of union-key index; typed string-map object patterns
- **codegen**: Harden union/AnyVal-key indexing; drop string-map pattern typing
- **runtime**: Declare libc malloc/free with c_void
- **vscode**: Don't fall back to first folder for inlay settings in multi-root workspaces
- **check**: Name the int-literal/annotated-callback conflict instead of the index-param error
- **check**: Don't apply the index-param check to a callback slot declared as a type variable
- **check**: Scope the index-check skip to literal-only type variables
- Honour test `replace` of generic functions under monomorphisation
- Route replaced generics through the boxed fallback
- **codegen**: Materialise numeric widening at returns, annotated fn vals, payloads and array indexes
- **check**: Check annotated function vals against their annotation
- **check**: Keep function-val annotations as the binding type; adapt differing literals
- **check**: Reconcile annotated function literals at the boundary instead of an AST adapter
- **codegen**: Materialize recursive nullable record fields when spreading into a map
- **codegen**: Box recursive nullable records in box_value, not just the spread path
- **check**: Guarded match arms no longer count towards exhaustiveness
- **check**: One rule for guarded else, hint via help, no arm cloning
- **check**: Revert unsound spread-source shortcut, add rejection regression test
- **check**: Reject test replace of std/iter combinators; test cross-module generic replace (#58)
- **check**: Reject replace only of inline-lowered exports via a shared list (#58)
- **check**: Check a val function literal against its function-type annotation (#38)
- **check**: Address review of annotated val literals (#38)
- **lsp**: Gate std/test run/report on structural Suite compatibility
- Give recursive nullable records (Tree | Null) one consistent runtime representation
- Address PR #70 review (eq box ownership, sum child read type, layout re-projection)
- **parse**: Scalar literal sub-patterns in object patterns were ignored
- **parse**: Literal object sub-patterns bind nothing, allow negatives, reject in destructuring
- **check**: Type-name sub-patterns in object patterns are per-field is-tests
- **check**: Decide object-pattern type sub-patterns in the checker
- **stdlib**: Defer readStream open errors to the terminal op; add typed Stream collect
- **stdlib**: Address review of stream collect/readStream changes
- **vscode**: No linux-x64 fallback on unsupported architectures
- **toolchain**: Fall back to strip when objcopy fails
- **vscode**: Ignore stale workspace folder in inlay-hint toggle scope
- **vscode**: Address review of platform fallback and stale-folder handling
- **check**: Propagate contextual int widening through roots, branches, Mod, generics
- **check**: Limit ADR-096 cast exemption to std/number casts; consistent fall-through; widen generic declared returns
- **check**: Report an argument's own error instead of 'no matching overload' (#85)
- **check,codegen**: Nested recursive/sum literals in containers behave like bind-first
- **check**: Type string-map object-pattern bindings (V | Null; V in match arms)
- **check**: String-map pattern review fixes (alias/nullable peeling, owned match bindings, docs)
- **codegen,check**: Resolve Named|Null fields by record name; keep debug info valid
- **codegen**: Box nullable sealed-record fields when materializing a record to a map
- **codegen**: Box raw inline nullable sealed records at dynamic boundaries; copy nested T|Null on materialize
- **check**: Only inherit tail position through if/match/block, never into constructions
- **check**: Keep ?? rhs in tail position; clear tail for match scrutinee, guards and fromJson value
- **check**: No dead-literal warning on undeclared keys or float-on-int; reword
- **ir**: Re-apply contextual int widening to annotated vals/vars in generic bodies (#83)
- **ir**: Widen compound targets and decide annotation concreteness at check time (#83)
- **codegen**: Correct ownership of a raw nullable record stored into a dynamic slot
- **codegen**: Read stored null / missing key from { K: T | Null } maps without deref (#103)
- **codegen**: Fix T | Null push/map-read leaks and route union/generic-key reads (#103 review)
- **compile**: Add compiler build fingerprint to module cache key
- **compile**: Hash only source files in the compiler fingerprint
- **ir**: Build array-destructure rest as a flat array for flat-scalar element types
- **ir**: Runtime-checked rest slice for array destructure and match-arm rest
- **check,ir**: Nested array/object destructuring and AnyVal array destructure (#108, #118)
- **parse,check,ir**: Test literal and nested sub-patterns in array patterns (#107)
- **check,ir**: Reject non-destructurable nested patterns, free nested fetches, bind match object rest
- **check,ir,parse**: Array-pattern review fixes (#107)
- **runtime**: Consistent float display (Float32 shortest round-trip, keep .0 in objects/maps)
- **runtime**: Box Float32 exactly as TAG_FLOAT32; format at f32 precision only for display
- **runtime**: Re-tag float maps on fused upsert; width-independent float value keys
- **check**: Empty literals no longer pin generic params; object literal checks against generic map param
- **check**: Narrow #113 fix to deferred empty [] and X|Null union unification
- **ir**: Free transient boxes leaked by array-pattern match and T|Null if/else bind
- **ir**: Avoid double release of Named|Null bind; free nullable-record match box; cover cell/global stores
- **ir**: Only register boxed-union nullable-record projections; per-registration TCO release
- **codegen**: Int-keyed map reads project named records; recursive map alias index (#102, #97)
- **monomorphize**: Bind value TypeVar of a self-recursive map alias to the unrolled map (#116)
- **check,ir**: Share self-recursive map alias unroll between checker and monomorphizer (#116)
- **check**: Check map-literal entries against the expected value type (#78)
- **check**: Push expected map into if/match/block bodies; tighten callback return hint (#78)
- **check**: Push expected array/map types into literals in returns, branches and nested fields (#106)
- **check**: Reject mismatched spreads in expected-typed array literals; keep array-value if/match branches on the infer path
- **ir**: Publish top-level destructured bindings as module globals
- **ir**: Own lazily-initialised destructured globals in imported modules
- **check**: Exhaustiveness for discriminant-literal, Boolean and tuple-arity arms
- **check**: Sound discriminant coverage (variant keys, nullable fields, has downgrade)
- **codegen**: Runtime-decided ownership for a raw nullable record stored into a dynamic slot
- **runtime,codegen,check**: Decoded { String: T } maps narrow and assign correctly
- **ir**: Reclaim field fetch and literal boxes in object-pattern tests; free projected nullable-record call args
- **ir**: Own nullable-record param reads; don't re-retain projected match binding
- **tests**: Repair integration.rs tests mangled by merge
- **ir**: Nullable-record RC fixes (WIP)
- Nested writes through map reads write through; widen flat AnyVal arrays; balanced int-key sets on dynamic containers
- **test**: Allow replace of std/iter intersperse/dedup/zipWith for non-stream receivers
- **test**: Extend stream-only replace to take/drop/etc; reject Stream-receiver calls of mocked exports
- **check**: Reject writes through a possibly-null record; stop place-narrowing nullable record fields
- Restore nullable record place narrowing; fix the runtime mis-read at its source (#141)
- Review of #152 - fault instead of widening flat arrays; confine to dynamic entry point
- **runtime**: FromJson/is on { String: T } validate and convert values
- **runtime**: Address #148 review (fused decode, strict is, int range, Error-shape)
- Groundwork for nullable sum children (#87, stage 0)
- Address #156 review — per-slot tail retain, borrowed tracking, projector
- Build array literals expected as AnyVal tagged, not flat (#154)
- Retag fresh scalar array literals bound to AnyVal at lowering (#154)
- Convert tagged AnyVal arrays when read back as typed flat arrays; retag more AnyVal sites (#154)

### Documentation

- Regenerate stale stdlib reference pages
- **site**: Render list continuations and keep code spans literal
- **site**: Harden list continuation, code-span and URL masking
- **site**: Exit non-zero when gen-stdlib cannot read or write a page
- Renumber the computed-keys ADR to ADR-092
- Renumber AnyVal-container ADR to ADR-093
- Document native-typed keys/values/entries/fromEntries for maps
- Regenerate stdlib/object.md for generic values/entries/fromEntries
- **install**: Note LIN_DOWNLOAD_URL is a test-only override
- Note linux-arm64 prebuilts; clarify VSIX hash wording
- Renumber stream ADR to ADR-097
- Fix wrap example value

### Features

- Link Linux programs with a bundled lld + static-musl toolchain
- Embed LLVM 22's lld in lin and stamp the bundled musl sysroot
- **check**: Type empty {} / [] call arguments from annotated lambda params
- **vscode**: Hide inlay type hints from a hover on the hint
- **check**: Computed keys `{ [expr]: v }` respect the map key type (integer-keyed maps)
- **stdlib**: Make values/entries/fromEntries generic over native map key and value types
- **check**: Warn when unsigned subtraction widens into a signed slot
- **check**: Widen integer arithmetic to the expected type before computing (#77)
- **check**: Warn on object-pattern literals that can never match the field type

### Other

- Merge pull request #21 from Lin-Language/fix/lsp-dot-call-signature-help

fix(lsp): signature help for dot calls
- Merge remote-tracking branch 'origin/master' into worktree-agent-a85db2ed928ff19d0
- Merge pull request #19 from Lin-Language/fix/lsp-std-test-dot-completion

fix(lsp): offer and auto-import std/test matchers/runners in dot completion
- Merge pull request #28 from Lin-Language/docs/regenerate-stdlib-pages

docs: regenerate stale stdlib reference pages; fix markdown renderer; CI drift check
- Merge remote-tracking branch 'origin/master' into worktree-agent-a0538877712ffde52
- Merge remote-tracking branch 'origin/master' into worktree-agent-a0538877712ffde52
- Merge pull request #18 from Lin-Language/feat/bundled-linker

feat: link Linux programs with a bundled lld + static-musl toolchain
- Merge origin/master
- Merge pull request #23 from Lin-Language/feat/seed-from-callback-annotation

feat(check): type empty {} / [] call arguments from annotated lambda params
- Merge remote-tracking branch 'origin/master' into worktree-agent-a6cc8fd936a6fdc34
- Merge remote-tracking branch 'origin/master' into worktree-agent-a6cc8fd936a6fdc34
- Merge remote-tracking branch 'origin/master' into pr20
- Merge pull request #20 from Lin-Language/feat/vscode-hide-inlay-hints

feat(vscode): hide inlay type hints from a hover on the hint
- Merge remote-tracking branch 'origin/master' into fix/lsp-signature-help-review
- Merge remote-tracking branch 'origin/master' into pr24
- Merge pull request #24 from Lin-Language/fix/lsp-signature-help-review

fix(lsp): signature help review follow-ups
- Merge pull request #46 from Lin-Language/fix/match-bare-literal-arms

fix(parse): reject bare match arms instead of treating them as else
- Merge branch 'master' into feat/computed-key-int-maps
- Merge remote-tracking branch 'origin/master' into feat/computed-key-int-maps
- Merge branch 'feat/seed-from-callback-annotation' into feat/computed-key-int-maps
- Merge remote-tracking branch 'origin/master' into feat/computed-key-int-maps
- Merge remote-tracking branch 'origin/master' into feat/computed-key-int-maps

Resolves the docs/DECISIONS.md conflict: master took ADR-089 (embedded lld + bundled static-musl toolchain), so this branch's computed-keys ADR is renumbered ADR-090 and its references updated.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/master' into feat/computed-key-int-maps

Brings in PR #23's final commits (retype_degenerate_empty_literal_args replacing the hint pass); call.rs is master's version, computed-key changes kept. Merged without conflicts.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #25 from Lin-Language/feat/computed-key-int-maps

feat(check): computed keys { [expr]: v } respect the map key type
- Merge remote-tracking branch 'origin/master' into fix/anyval-int-index
- Merge origin/feat/computed-key-int-maps
- Merge pull request #47 from Lin-Language/fix/nullable-sealed-record-spread

fix(codegen): materialise nullable sealed record spread sources before map merge
- Merge remote-tracking branch 'origin/master' into fix/anyval-map-value-assignability
- Merge origin/master into fix/anyval-map-value-assignability

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #49 from Lin-Language/fix/anyval-map-value-assignability

fix(check): reject { K: AnyVal } -> { K: Concrete } and AnyVal[] -> Concrete[]
- Merge branch 'master' into worktree-agent-ace181e2f8384d033
- Merge remote-tracking branch 'origin/master' into feat/typed-values-entries

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/master' into feat/typed-values-entries

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/master' into feat/typed-values-entries

Conflicts resolved: data/index.rs (keep the ADR-090 generic-key set branch, adopt #25's
int_map_key_to_i64 widening) and docs/DECISIONS.md (ADR-090 then ADR-092).

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #26 from Lin-Language/feat/typed-values-entries

feat(stdlib): generic typed values / entries / fromEntries over { K: V }
- Merge pull request #51 from Lin-Language/fix/match-arm-hints

fix(parse): quote bare match-arm hints from source; Name/when hints; inline-match arms
- Origin/master into fix/anyval-int-index
- Merge pull request #59 from Lin-Language/chore/ffi-malloc-sig-and-install-url

fix(runtime): declare malloc/free with c_void; note LIN_DOWNLOAD_URL is test-only
- Merge pull request #61 from Lin-Language/fix/vscode-multiroot-inlay-scope

fix(vscode): don't default inlay-hint toggles to the first folder in multi-root workspaces
- Merge origin/master into fix/int-literal-callback-conflict-msg

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #57 from Lin-Language/fix/int-literal-callback-conflict-msg

fix(check): don't apply the iterator index-param check to a generic callback slot
- Origin/master into fix/replace-specialised-generics
- Merge pull request #55 from Lin-Language/fix/replace-specialised-generics

fix: honour test replace of generic stdlib functions at specialised call sites
- **check**: Restore master's function-val/var annotation handling
- Merge origin/master into fix/unsigned-widening-and-map-index

Resolve append-append conflicts in crates/lin/tests/integration.rs and docs/DECISIONS.md
(keep both sides; ADR-089 from master ordered before ADR-091).

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master into fix/unsigned-widening-and-map-index

Picks up PR #23's final commits (no conflicts).

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master (PR #25) into fix/unsigned-widening-and-map-index

Resolve the docs/DECISIONS.md append conflict (ADR-091 then ADR-092) and point the
array_index_to_i64 doc comment / ADR-091 at the now-merged int_map_key_to_i64.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master into fix/unsigned-widening-and-map-index

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #27 from Lin-Language/fix/unsigned-widening-and-map-index

fix: widen narrow ints at lambda returns; unsigned array indexes; signed narrow record fields
- Merge pull request #63 from Lin-Language/fix/spread-recursive-union-records

fix(codegen): box recursive nullable record fields correctly when spreading a sealed record into a map
- Merge pull request #65 from Lin-Language/fix/guarded-else-exhaustiveness

fix(check): guarded arms never count toward match exhaustiveness
- Merge origin/master into fix/map-spread-check-cost

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master into fix/map-spread-check-cost

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #54 from Lin-Language/fix/map-spread-check-cost

perf(check): skip speculative re-check for simple map-spread sources; strengthen UInt64 slot-walk test
- Merge origin/master into feat/unsigned-subtraction-warning

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master into feat/unsigned-subtraction-warning

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #56 from Lin-Language/feat/unsigned-subtraction-warning

feat(check): warn when an unsigned subtraction widens into a signed slot
- Merge pull request #67 from Lin-Language/fix/replace-cross-module

fix(check): reject test replace of std/iter combinators; document cross-module replace scope
- Merge remote-tracking branch 'origin/master' into fix/fn-val-annotation

# Conflicts:
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge origin/master into fix/fn-val-annotation

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #60 from Lin-Language/fix/fn-val-annotation

fix(check): check a val function literal against its annotation; widen at the function boundary
- Merge pull request #62 from Lin-Language/fix/lsp-suite-structural

fix(lsp): gate std/test run/report dot completion on structural Suite compatibility
- Origin/master into fix/union-key-index
- Merge remote-tracking branch 'origin/master' into fix/recursive-nullable-records
- Merge pull request #70 from Lin-Language/fix/recursive-nullable-records

fix: consistent raw-pointer representation for nullable sealed records (recursive Tree | Null); typed-map ==
- Merge pull request #69 from Lin-Language/ci/arm64-and-vsix-hash

ci: ship linux-arm64 binaries/VSIX; assert published VSIX matches the verified one
- Merge pull request #73 from Lin-Language/fix/object-pattern-null-field

fix(parse): non-string literal sub-patterns in object patterns test the field value
- Merge pull request #72 from Lin-Language/perf/smaller-musl-runtime

perf(toolchain): shrink bundled musl runtime 57 MB -> 32 MB
- Merge pull request #75 from Lin-Language/fix/object-pattern-type-subpatterns

fix: type-name sub-patterns in object patterns test the field's type
- Origin/master into fix/union-key-index
- Merge pull request #66 from Lin-Language/fix/union-key-index

fix: own both arms of AnyVal-key indexing; dispatch array-arm unions by tag; non-int/str keys -> Null
- Merge pull request #80 from Lin-Language/fix/stream-pipeline-errors

fix(stdlib): readStream defers open errors to the terminal op; typed collect<T>
- Merge pull request #92 from Lin-Language/fix/vscode-and-toolchain-nits

fix: VS Code unsupported-arch fallback and stale folder scope; toolchain strip fallback
- Origin/master into feat/contextual-int-widening
- Merge pull request #79 from Lin-Language/feat/contextual-int-widening

feat(check): widen integer arithmetic to the expected type before computing
- Merge pull request #96 from Lin-Language/fix/overload-arg-error

fix(check): report an argument's own error instead of 'no matching overload'
- Merge pull request #93 from Lin-Language/fix/string-map-pattern-types

fix: type string-map object-pattern bindings (V | Null in destructuring, V in match arms)
- Merge remote-tracking branch 'origin/master' into fix/nested-recursive-literals

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge pull request #100 from Lin-Language/perf/lsp-analysis-typeenv

perf(lsp): keep only type_decls in Analysis; single receiver walk; retry failed Suite lookup
- Merge master into fix/tco-nested-calls

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #122 from Lin-Language/fix/nested-recursive-literals

fix: nested literals of recursive/sum types inside arrays and map literals
- Merge origin/master; dead-literal warning covers string-map fields

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #95 from Lin-Language/fix/dead-literal-pattern-warning

feat(check): warn on object-pattern literals that can never match the field type
- Merge remote-tracking branch 'origin/master' into fix/widening-generic-vals
- Merge pull request #121 from Lin-Language/fix/widening-generic-vals

fix: contextual widening applies to annotated vals/vars inside generic bodies
- Merge pull request #129 from Lin-Language/fix/mutually-recursive-records

fix(codegen): box nullable sealed-record fields correctly when materialising a record to a map
- Origin/master into fix/tco-nested-calls (append-only test conflicts)
- Merge pull request #115 from Lin-Language/fix/tco-nested-calls

fix(check): only inherit tail position where it's genuine (fixes nested-call TCO miscompile)
- Merge origin/master
- Merge origin/master
- Merge origin/master into fix/nullable-record-map-values

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/nullable-record-map-values (append-only test conflicts)
- Merge remote-tracking branch 'origin/master' into fix/cache-compiler-fingerprint
- Merge remote-tracking branch 'origin/master' into fix/rest-binding-interpolation
- Merge origin/master
- Merge origin/fix/nested-array-destructure
- Merge origin/master into fix/nested-array-destructure

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/nested-array-destructure (CACHE_FORMAT_VERSION → 11)
- Merge origin/fix/nested-array-destructure
- Origin/master into fix/array-pattern-literals (append-only test conflicts)
- Merge remote-tracking branch 'origin/master' into fix/float-display

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge origin/master into fix/float-display

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/fix/float-display' into fix/float-display

# Conflicts:
#	crates/lin/tests/integration.rs
- Origin/master into fix/float-display (append-only test conflicts)
- Origin/master into fix/generic-inference-edges; restore test_recursive_record_projection_outer_reference_and_union_alias dropped by an earlier conflict resolution
- Merge origin/master into fix/small-leaks

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/nested-array-destructure (append-only test conflicts)
- Merge origin/master into fix/map-record-values

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/master into fix/recursive-map-alias-generics (append-only test conflicts)
- Merge origin/master into fix/map-record-values

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/feat/contextual-int-widening' into fix/computed-key-expected-value-type
- Merge remote-tracking branch 'origin/feat/contextual-int-widening' into fix/computed-key-expected-value-type
- Merge origin/master into fix/computed-key-expected-value-type

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Origin/fix/computed-key-expected-value-type
- Origin/master into fix/computed-key-expected-value-type (append-only test conflicts)
- Origin/master into fix/computed-key-expected-value-type (append-only test conflicts)
- Merge pull request #81 from Lin-Language/fix/computed-key-expected-value-type

fix(check): map literals and lambda bodies take their expected map type (computed-key values)
- Origin/master into fix/array-map-literal-expected-types
- Merge pull request #127 from Lin-Language/fix/array-map-literal-expected-types

fix(check): array and map literals take their expected element types in returns, branches and nested fields
- Merge remote-tracking branch 'origin/master' into fix/toplevel-destructure-globals
- Merge origin/master into fix/toplevel-destructure-globals

Publish string-map destructure bindings (the Index path from #93) as
globals too; add a top-level string-map destructure closure test.

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge origin/master into fix/toplevel-destructure-globals

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #99 from Lin-Language/fix/toplevel-destructure-globals

fix(ir): publish top-level destructured bindings as module globals
- Origin/master into fix/map-record-values
- Merge pull request #117 from Lin-Language/fix/map-record-values

fix: int-keyed map reads use the full value conversion; recursive map aliases index correctly
- Origin/master into fix/recursive-map-alias-generics
- Merge pull request #131 from Lin-Language/fix/recursive-map-alias-generics

fix(ir): bind V to the named map for self-recursive map aliases in generic calls
- Origin/master into fix/nested-array-destructure
- Merge pull request #120 from Lin-Language/fix/nested-array-destructure

fix: nested array patterns and destructuring; AnyVal array destructure dispatches by tag
- Merge remote-tracking branch 'origin/master' into fix/exhaustiveness-coverage
- Merge origin/master into fix/exhaustiveness-coverage

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge pull request #128 from Lin-Language/fix/exhaustiveness-coverage

fix(check): exhaustiveness recognises discriminant, Boolean and tuple-arity coverage
- Origin/master into fix/small-leaks
- Merge pull request #133 from Lin-Language/fix/small-leaks

fix(ir): free transient match scrutinee boxes; release if/else-projected T | Null records
- Origin/master into fix/generic-inference-edges
- Merge pull request #135 from Lin-Language/fix/generic-inference-edges

fix(check): empty-literal args defer to siblings; object literal into generic { String: V } param
- Origin/master into fix/float-display
- Merge pull request #134 from Lin-Language/fix/float-display

fix(runtime): consistent float display — Float32 shortest round-trip, whole floats keep .0 everywhere
- Origin/master into fix/array-pattern-literals
- Merge pull request #124 from Lin-Language/fix/array-pattern-literals

fix: literal and type elements in array patterns are tested, not ignored
- Origin/master into fix/cache-compiler-fingerprint
- Merge pull request #142 from Lin-Language/fix/cache-compiler-fingerprint

fix(compile): add compiler build fingerprint to module cache key
- Origin/master into fix/nullable-record-map-values (route map_slot_to_result's T | Null arm through nullable_record_from_borrowed_tagged)
- Merge pull request #119 from Lin-Language/fix/nullable-record-map-values

fix(codegen): stored null in a { K: T | Null } map reads as null instead of crashing
- Merge pull request #147 from Lin-Language/fix/restore-corrupted-tests

test: restore two integration tests corrupted by a merge resolution
- Merge origin/master
- Cheap structural is-map check
- Merge origin/master (test file: keep both)
- Merge remote-tracking branch 'origin/master' into fix/decoded-value-narrowing
- Merge fix/small-leaks
- Merge origin/master into fix/object-pattern-leak

Claude-Session: https://claude.ai/code/session_0162eiCfzQqRZueLaDgeX2UP
- Merge remote-tracking branch 'origin/fix/object-pattern-leak' into fix/object-pattern-leak
- Merge fix/object-pattern-leak
- Merge origin/master
- Merge remote-tracking branch 'origin/master' into fix/nullable-record-call-match
- Merge pull request #144 from Lin-Language/fix/nullable-record-call-match

fix(ir): retain T | Null sealed-record local reads; don't double-retain fresh match projections
- Origin/master into fix/decoded-value-narrowing
- Merge pull request #145 from Lin-Language/fix/decoded-value-narrowing

fix: decoded { String: T } maps narrow and assign correctly
- Origin/master into fix/box-inline-nullable-record
- Merge pull request #140 from Lin-Language/fix/box-inline-nullable-record

fix(codegen): box raw nullable sealed records at dynamic sinks; copy nested T | Null on materialise
- Merge pull request #150 from Lin-Language/fix/mock-iter-combinators

Allow mocking std/iter intersperse/dedup/zipWith with replace
- Merge pull request #151 from Lin-Language/fix/nullable-field-mutation

fix: writes through a nullable record field no longer panic the compiler (#141)
- Merge pull request #152 from Lin-Language/fix/container-nested-writes

fix: container nested writes (#146, #149)
- Merge remote-tracking branch 'origin/master' into fix/fromjson-map-validation
- Merge pull request #153 from Lin-Language/fix/fromjson-map-validation

fix: fromJson/is on { String: T } validate and convert values
- Merge pull request #22 from Lin-Language/release/next

chore: release v1.3.0
- Merge origin/master
- Merge remote-tracking branch 'origin/master' into fix/anyval-literal-tagged
- Merge pull request #155 from Lin-Language/fix/anyval-literal-tagged

fix: build AnyVal-expected array literals tagged (#154)
- Merge origin/master
- Merge pull request #156 from Lin-Language/perf/nullable-recursive-sums-stage1

fix: groundwork for nullable sum children (#87, stage 0)

### Performance

- **check**: Skip speculative map-spread check for context-independent sources
- **toolchain**: Shrink the musl runtime archive (55 MB -> 32 MB)
- **lsp**: Keep only type decls in Analysis, compute dot receiver once, retry failed Suite lookup

### Refactor

- **check**: Replace callback-annotation hint pass with a last-resort retype
## [1.2.1](https://github.com/Lin-Language/Lin/compare/v1.2.0...v1.2.1) - 2026-11-25

### Bug Fixes

- **vscode**: Don't follow symlinks during .lin/.test.lin workspace discovery
- **stdlib**: String length counts codepoints
- **codegen**: Hoist string interpolation parts buffer to the entry block
- **codegen**: Prove flat Scalar | Null temps instead of sniffing LLVM value kinds
- **runtime**: Unique dedupes sealed-record arrays structurally
- **codegen**: String interpolation of typed index-signature maps
- **check**: Narrow 'is Error' arm binding to the Error union member
- **ir**: Remap match-pattern bound slots when re-homing imported generic bodies
- **codegen**: Box recursive sum types correctly through reduce accumulators and map reads
- **fmt**: Preserve unary minus instead of rewriting to 0 - x
- **check**: Push tuple return type into if/match branches; reject tuple to flat numeric array
- **check**: Accept integer literal argument for a literal-union parameter
- **check**: Form tuple pairs for a flatMap callback returning [[k, v]]
- **check**: Apply compound null narrowing in expected-type if branches
- **test**: Run accepts an array of suites; fail files that report zero tests
- **ir**: Materialize sum-typed if/match branch into a non-sum union merge
- **examples**: Treat nodes missing from the dist map as unreachable in dijkstra
- **examples**: Return 500 when the index template fails to render
- **lower**: Convert tuple to packed numeric array instead of rejecting the assignment
- **ir**: Release superseded reduce accumulator boxes for union accumulators
- **check**: Reject overload calls made ambiguous by an AnyVal argument

### Documentation

- **spec**: AnyVal arguments must resolve overloads unambiguously

### Other

- Merge branch 'fix/string-length-codepoints'
- Merge branch 'master' into worktree-agent-aa7b3bc22098b6bbc
- Merge branch 'refactor/idiomatic-examples'
- Merge branch 'worktree-agent-aaefb1886d37b3599'
- Merge branch 'worktree-agent-aa6aa3a68852a1f8a'
- Merge branch 'worktree-agent-a602b423b8f32bbcc'
- Merge branch 'worktree-agent-a4e56394b87db057d'
- Merge branch 'worktree-agent-ae581e09e138c94b6'
- Merge branch 'master' into fix/flat-nullable-returns

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge branch 'fix/flat-nullable-returns'
- Merge branch 'master' into fix/interp-alloca-in-loop
- Merge branch 'fix/interp-alloca-in-loop'
- Merge branch 'worktree-agent-a987e94f155c4c718'
- Merge branch 'worktree-agent-aaba718f32dea60ff'
- Merge branch 'worktree-agent-a43bd5815ce5d28b0'
- Merge branch 'worktree-agent-a5c8229ddafb810d5'
- Merge branch 'master' into perf/flat-nullable-phase1-2
- Merge branch 'perf/flat-nullable-phase1-2'
- Merge branch 'master' into fix/sumnode-null-repr-oracle
- Merge branch 'fix/sumnode-null-repr-oracle'
- Merge branch 'master' into fix/test-run-array-of-suites
- Merge branch 'fix/test-run-array-of-suites'
- Merge branch 'fix/anyval-overload-ambiguity'
- Merge branch 'test/is-type-coverage'
- Merge pull request #17 from Lin-Language/release/next

chore: release v1.2.1

### Performance

- **codegen**: Test null inline on boxed unions
- **codegen**: Read Scalar | Null map entries without boxing

### Refactor

- **examples**: Idiomatic calc — shared result module, literal-union kinds, while-based lexer
- **examples**: Idiomatic report — countBy/flatMap, no sentinel path, dot calls
- **examples**: Idiomatic processes — Outcome literal union, flatMap, no toString
- **examples**: Drop redundant toString, val for never-reassigned maps
- **examples**: Idiomatic event-transfers — top-level program, stream adapters, shared SAMPLE
- **examples**: Idiomatic raspberry-controller — while/map over recursion, key consts, whole-value tests
- **examples**: Idiomatic sdl — reduce frame loops, shared render module, Axis record, trim unused constants
- **examples**: Idiomatic web-server — shared fixtures, while/groupBy routing, typed handler arms
- **examples**: Dot-form calls, drop stale ADR and ASan comments
- **examples**: Dot-form length/push/slice calls
- **examples**: Report uses std/array unique instead of hand-rolled uniqueRecords
- **examples**: Use 'is Error' arm in processes/task
- **examples**: Inline mapOk test thunks, drop stale workaround note
- **examples**: Drop redundant ?? now that is Error narrows message to String
- **examples**: Use tuple types for key pairs and motor duties
- **codegen**: Drop struct-kind sniffing for flat nullable temps
- **parse**: Represent unary minus as UnaryOp::Neg instead of desugaring to 0 - x
- Use unary minus instead of 0 - x in stdlib and nbody
## [1.2.0](https://github.com/Lin-Language/Lin/compare/v1.1.0...v1.2.0) - 2026-09-21

### Bug Fixes

- **ir**: Gate the native match compare on the literal's value, not its type
- **runtime**: Return the interned descriptor, not the racing thread's own
- **vscode**: Stop auto-indent yanking `else` and top-level lines to the wrong column
- **vscode**: Surface test files whose binary crashed instead of an empty run
- **check**: Occurs-check TypeVar bindings so zonking can't recurse forever
- **lsp**: Recover the dot receiver's type so completion filters on it
- **lsp**: Drop superseded edits instead of republishing their diagnostics
- **lsp,vscode**: Don't offer run lenses for files `lin test` won't run
- **test**: Name the hung test on timeout, keep its output, and kill the child

### Documentation

- **spec**: Describe the real narrowing-cast overload pairs, not narrowTo*
- **bench**: Record that raptor's day_of_week duplication is intentional
- **exercises**: Make binary search reference solution recursive

### Features

- **lsp**: Complete unimported stdlib names in identifier position

### Other

- Merge branch 'fix/match-literal-union-boxing'

Dispatch scalar-scrutinee literal matches on native integer compares instead
of boxing both operands and calling lin_tagged_eq per arm.
- Merge branch 'perf/date-redundant-work'

Remove redundant civil-date conversions from dayOfYear and the runtime
year-day path, and correct the stale narrowTo* spec text.
- Merge branch 'fix/vscode-test-runtime-fail'
- Merge branch 'master' into worktree-agent-add847d9a86ac9396
- Merge branch 'worktree-agent-add847d9a86ac9396'
- Merge branch 'master' into perf/lsp-completion
- Merge branch 'perf/lsp-completion'

Claude-Session: https://claude.ai/code/session_01LzLGpvSxCcYiTwBsNcRFqk
- Merge branch 'perf/lsp-responsiveness'

Claude-Session: https://claude.ai/code/session_01LzLGpvSxCcYiTwBsNcRFqk
- Merge branch 'fix/test-lens-gating'
- Merge branch 'fix/test-timeout-reporting'
- Merge branch 'docs/binary-search-recursive-solution'
- Merge pull request #16 from Lin-Language/release/next

chore: release v1.2.0

### Performance

- **ir**: Dispatch scalar-scrutinee literal matches on native compares
- **datetime**: Compute dayOfYear from a month-offset table
- **runtime**: Derive the year-day from a month table, not a second civil conversion
- **lsp**: Cache checked import modules and workspace export types
- **lsp**: Keep caches warm across edits and share one analysis per edit
## [1.1.0](https://github.com/Lin-Language/Lin/compare/v1.0.0...v1.1.0) - 2026-07-10

### Bug Fixes

- **runtime**: Two frozen() crashes — int-keyed map keys + shared record-array shells
- **runtime**: Lin_rc_release missing IMMORTAL_RC guard (asymmetry with retain)
- **codegen**: NullableRecord vs null compared its refcount byte as a tag
- **ir**: CK.2 is-elision must use exact tag identity, not is_compatible widening
- **ir**: Add nonneg:false to CL.3 devirt Index sites (CK.1 field; semantic merge fix)
- **check**: Cross-module recursive union type hangs type-checker
- **ir**: Nested if/else literal-union record repr mismatch → segfault
- **ir**: Keep repr SumNode oracle strict; homogenization alone fixes litunion record
- **codegen**: Union combinator closure ABI mismatch → segfault
- **codegen**: Sum-union callback return stored unboxed → segfault
- **ir**: Gate REC-CPR is-T ptr-null fast path on target==inner record
- **codegen**: Sum-union callback return stored unboxed → segfault (v2)
- **ir**: RC leak in coerce_if_branch concrete-concrete arm (owned=is_rc_type)
- **ir**: Null-guarded FieldGet for {String:SealedRecord} map value field access
- **runtime**: Frozen 0xFD→0xFE repack size-uniformity guard + soundness proof (B3)
- **runtime**: Four RC/safety hardening fixes (B1)
- **codegen**: Repr-aware SumNode-field release in FieldSet + sealed-array-field guard
- **checker**: Is/match on union alias with record members uses structural check
- **runtime**: Drop unsound tagged_release TAG_FUNCTION arm (double-free on RAPTOR)
- **runtime**: CSV column projection — decode cols as raw LinArray, not TaggedVal
- **ir**: Substr-fuse must disqualify slice temps used as Index/IndexSet object or value
- **ir**: Getset-fuse must disqualify a call in the get->set window (dangling-slot UAF guard)
- **ir**: Empty-array guard in inline sealed-record sort
- **codegen,ir**: Adopt mimalloc-exposed RC/codegen fixes from fix/json-view-uaf
- **runtime**: Close double-free of stream transform closure on fault path
- **codegen**: Retain SumNode on sealed-record FieldSet when types structurally differ
- **codegen**: Match forward-decl signature for cross-module flat-union returns
- **compile**: Point parse errors at the imported file, not the entry file
- **check**: Reject nullable array index as compile-time type error
- **ir**: Exactly-once reclaim for sealed array/record aliased through AnyVal
- **ir**: Materialize packed-array-element views captured into closures
- **codegen**: Chained int-map index m[a][b] with a boxed key inside a closure
- **parse**: Index-signature record hint fires on newline-separated bare keys
- **check**: Coerce array literal to a union's tuple member; strip Null on nullable index-assign
- Union / nullable-record representation soundness (3 IR/codegen bugs)
- **ir**: Coerce flat scalar-nullable union at the closure/return ABI boundary
- **fmt**: Make formatting idempotent — blank line before chain-rooted statement dropped on re-format
- **fmt**: Preserve import-foreign inner comments + val-run = alignment
- **ir**: Partial application of generic functions crashed codegen
- **codegen**: Sumnode SumDesc kind-5 namespace violation + materializer double-free
- **runtime**: Content-verify heap-desc memo to prevent stale-descriptor UAF

### Documentation

- **perf**: Record take-five RELEASE outcome + measure-in-release lesson
- **perf**: Fold take-five findings into PERFORMANCE.md §5.9, delete the plan doc
- **perf**: §5.10 — records aren't maps; the RAPTOR wall is reference-record memory latency
- Compiler-cleanup campaign brief (soundness/RC/stdlib/AnyVal)
- **perf**: Correct AnyVal field-access mechanism (tag-dispatch + O(1) map_get, not O(n) scan)
- Record compiler-cleanup campaign outcome (WS-A/B/C/D merged; B1 false-positive; AnyVal verdict)
- Remove project-cleanup-compiler.md (campaign complete + merged)
- **perf**: §5.12 — string-interning keystone (-22%), RC-read, closure-devirt; the serializing-vs-overlapped cut line
- **perf**: §5.12 update — both structural lanes paid off (IntUnion -12%, inline-0xFD -3.3%)
- **perf**: Record nbody campaign (1319→358ms, 3.7×) + memory-latency wall
- **exercises**: Add 30 progressive AoC-style Lin exercises
- Fold ASYNC_DESIGN.md into SPECIFICATION.md §24
- **perf**: Update §5.13 nbody — final 319ms (4.1×) + sound-bounds-elision pays where crude probe didn't + data-ptr-hoist neutral
- Rewrite MEMORY_MANAGEMENT.md to match ground truth
- Rationalise ADRs — remove reversed/abandoned decisions, fix numbering note
- **perf**: Add §5.14 knucleotide 216→115ms (−47%) — substring + get-set map-key fusion
- **perf**: §5.15 RAPTOR GROUP 1881→1029ms — allocation was the lever, not map_get_int
- **perf**: §5.16 RC-elide borrowed FieldGet/Index — GROUP −5.1%, RANGE −4.4%
- **perf**: §5.17 RAPTOR scan-loop unboxing + row hoists — GROUP −11%, RANGE −9%; walk-skip neutral
- **exercises**: Single nav entry, self-contained stubs, bigger tests, de-themed

### Features

- **runtime**: LIN_VERIFY_REPR report-only record→map conversion verifier (Stage 1)
- **types**: Add Type::Frozen<T> — immutable-proof wrapper for sealed-array strided reads
- **stdlib**: Range accepts unsigned and wider integer bounds
- **stdlib**: Add findMap to std/iter

### Other

- Merge pull request #8 from Lin-Language/release-plz-2026-06-07T17-31-30Z

chore: release v1.0.0
- Clean up
- Update lin-agent
- Add new performance plan
- Merge branch 'master' into perf/range-for-fusion-fix
- Merge branch 'fix/crossmod-recursive-type-hang'
- Merge branch 'fix/litunion-record-repr'
- Merge branch 'refs/heads/master' into take5/integration3
- Merge branch 'fix/litunion-union-combinator-segfault'
- Merge branch 'fix/sumunion-map-box'
- Revert "Merge branch 'fix/sumunion-map-box'"

This reverts commit 42a3db88e7e18ee5f3c9250bae7d0b48a28ffffd, reversing
changes made to 260088d6ce5c1954f25697324c5dd4bebb3d9483.
- Merge branch 'fix/litunion-record-repr' into integ/examples-and-fixes
- Merge branch 'idiom/example-cleanups' into integ/examples-and-fixes
- Merge branch 'integ/examples-and-fixes' into examples/idiom-and-tidy
- Merge branch 'master' into examples/idiom-and-tidy
- Merge branch 'master' into examples/idiom-and-tidy
- Merge branch 'fix/sumunion-map-box-v2'
- Merge branch 'master' into examples/idiom-and-tidy
- Merge branch 'examples/idiom-and-tidy'
- Merge branch 'refs/heads/master' into take5/combo
- Merge branch 'refs/heads/master' into take5/combo
- Merge branch 'refs/heads/master' into take5/frozenrc
- Merge branch 'refs/heads/master' into take5/frozenrc
- Merge branch 'refs/heads/master' into take5/coercefin
- Merge branch 'refs/heads/master' into take5/stridespec
- Merge branch 'repr/s4b-E2' into repr/single-form
- Merge branch 'repr/s4b-E3' into repr/single-form
- Merge perf/csv-column-projection: recordRows column projection
- Merge docs/anyval-access-mechanism: correct AnyVal field-access mechanism
- **csv**: RecordRows returns Stream<{String:String}>
- Merge perf/type-csv-rows: recordRows returns Stream<{String:String}>
- Merge branch 'refs/heads/master' into cleanup/a1
- Merge branch 'refs/heads/master' into cleanup/b2
- Merge branch 'refs/heads/master' into cleanup/b1
- Merge perf/llvm-mem-attrs: structural LLVM memory-effect attributes for runtime fns
- Merge branch 'refs/heads/master' into cleanup/c
- Merge branch 'refs/heads/master' into cleanup/b1
- Merge branch 'refs/heads/master' into cleanup/b3
- Merge master (csv type refinement + llvm mem attrs) into CSE branch
- **check**: Replace AnyVal placeholder in arrayAllocateFilled intrinsic with generic TypeVar
- **check/ir**: Audit and document all AnyVal inference fallbacks (WS-D2)
- Merge master into CSE branch pre-merge
- Merge perf/ir-redundant-read: escape-gated redundant-read CSE (Index/FieldGet) + LIN_NO_CSE gate + benchmark
- Merge branch 'refs/heads/master' into repr/single-form
- Merge branch 'refs/heads/master' into perf/tn
- Merge branch 'refs/heads/master' into perf/intunion
- Revert "perf(raptor): thread Frozen<T> through scanner — strided trip/stopTime reads (value-layout Stage 1)"

This reverts commit 495fd9227e9810a685c01b854a73d323b744c3f2.
- Revert "feat(types): add Type::Frozen<T> — immutable-proof wrapper for sealed-array strided reads"

This reverts commit c5b1b5c50eba952997c0577521bc6fbde58c49ef.
- Merge spike1-prep: perf(codegen) eliminate box/unbox cycle in sproj TAG_RECORD arm (−38% RAPTOR PREP)
- Merge branch 'master' into spike2-prep
- Merge spike2-prep: perf(ir) PATH-1 packed-view for some/every over sealed-record arrays (−4% PREP)
- Merge branch 'master' into spike3-prep
- Merge spike3-prep: perf(ir) fuse range(a,b,step).for(f) to native i32 counter loop
- Merge r2c-closdevirt: perf(ir) inline merge sort for sealed-record arrays — devirt comparator + kill projection cascade (−53% PREP)
- Merge r2a-projoffset: perf(codegen) const-offset GEP in TAG_RECORD projection arm (general projection win)
- Merge r3a-interp: perf(ir) lower string interpolation to single lin_string_build_n call (−6% PREP)
- Merge branch 'master' into bench/new-workloads
- Merge branch 'bench/new-workloads'
- Merge r3b-mapjoin: perf(ir) fuse xs.map(f).join(sep) into single-buffer build (−7% PREP)
- Merge r3c-sinkpure: perf(ir) sink pure single-branch-used val into its branch (general alloc-skip)
- Merge nbody-rc-elide: elide RC retain/release on read-only global array reads
- Merge nbody-sqrt: lower sqrt to llvm.sqrt.f64 intrinsic
- Merge nbody-borrow-args: pass non-escaping array args by borrow (no retain/release)
- Merge branch 'master' into spike-seal-a
- Merge branch 'spike-seal-a'
- Merge r4b-sealedalloc: perf(ir) close map-join packed-view gap for sealed-record element reads (general)
- **dijkstra**: Generate graph in-code, like-for-like across all languages
- Merge master into perf/nbody (incorporate seal/packed-view perf work)
- Merge perf/nbody: nbody 1319→358ms (3.7×) via RC-elide on global array reads, sqrt→llvm.sqrt intrinsic, and borrow non-escaping array args
- Merge branch 'master' into bench/dijkstra-like-for-like
- Merge branch 'bench/dijkstra-like-for-like'
- Merge branch 'master' into nbody-res-a
- Merge branch 'nbody-res-a'
- Merge branch 'master' into exercises-aoc
- Merge branch 'master' into nbody-res-b
- Merge branch 'nbody-res-b'
- Merge branch 'docs/fold-async-design'
- Merge branch 'docs/rewrite-memmgmt'
- Merge r6-interpjoin: perf(ir) fuse interpolation parts directly into map-join buffer (kill per-stop fragment allocs)
- Remove doc
- Merge branch 'docs/rationalise-adrs'
- Merge branch 'master' into posidx-a
- Merge branch 'posidx-a'
- Merge branch 'master' into ph3-a
- Merge branch 'ph3-a'
- Merge master into kn-getset (knucleotide substring + getset map fusion)
- Merge kn-getset: knucleotide 216→115ms (−47%) via substring→byte-slice map-key fusion + get-set upsert fusion

Two new IR passes (substr_map_fuse, getset_map_fuse) + runtime byte-keyed map ops
(lin_map_get_bytes pub, lin_map_set_bytes, lin_map_upsert_slot_bytes). A substring used
only as a map key skips heap allocation; a get-then-set on the same key lowers to one
probe. Three soundness fixes during review (value-use disqualification, call-in-window
dangling-slot guard) each locked with a regression test. RESULT=248211949 + RAPTOR digest
26203913/773022892/139 exact; valgrind clean.
- Tidy up
- Merge branch 'master' into perf/load-campaign
- Merge branch 'fix/sumnode-uaf'
- **raptor**: Delete the lin and lin-typed ports, keep lin-manually-typed
- Merge branch 'bench/raptor-prune'
- Merge branch 'fix/cross-module-parse-error-location'
- Clean up
- Merge branch 'master' into load-campaign-wt
- Merge branch 'master' into perf/raptor-flat-stoptimes

# Conflicts:
#	benchmarks/compare/raptor/lin-manually-typed/src/raptor/raptor-algorithm-factory.lin
#	benchmarks/compare/raptor/lin-manually-typed/src/raptor/raptor-algorithm.lin
#	benchmarks/compare/raptor/lin-manually-typed/src/raptor/raptor-algorithm.test.lin
#	benchmarks/compare/raptor/lin-manually-typed/src/raptor/route-scanner.lin
#	benchmarks/compare/raptor/lin-manually-typed/src/raptor/scan-results.test.lin
#	crates/lin-codegen/src/codegen/mod.rs
- Merge branch 'master' into perf/raptor-flat-stoptimes
- Merge branch 'master' into perf/raptor-flat-nodegoru
- Merge master into perf/loop-vectorize
- Merge commit '1cc3927b' into feat/cross-module-inline
- Revert "perf(ir): cross-module inlining of trivially-pure imported functions"

This reverts commit e22f6fb796c0c459dc31f2e6c5c429aae19af31a.
- Stage-1 flat stopTimes + bit-packed flags + stopIds rename (on current master 6fdcb6da)
- Merge branch 'master' into fix/tuple-in-union-coerce
- Merge branch 'master' into perf/raptor-drop-trip
- Merge branch 'master' into worktree-agent-a48c8c42966b2a2fb
- Merge branch 'master' into perf/raptor-drop-trip
- WIP raptor clean up
- Merge branch 'fix/sumnode-kind5-namespace'
- Merge branch 'master' into perf/group-scan-unbox
- Merge branch 'latest-master-tmp' into worktree-agent-a4a38ad2e8462715f
- Merge master into fix/partial-apply-generic
- Merge pull request #15 from Lin-Language/release/next

chore: release v1.1.0

### Performance

- **runtime**: Fast hasher for LITERAL_CACHE (was SipHash)
- **codegen**: Emit string literals as constant LinString globals
- **codegen**: Keep records PACKED into mixed-union value slots (TAG_RECORD)
- Perf notes
- **ir**: Fuse range().for() into a native counter loop post-monomorphization
- **ir**: Recognize overloaded/monomorphized flat producers (no tagged reads)
- **codegen**: Mark user functions Internal linkage (INT E0.2)
- **codegen**: Add opt-in profile-guided optimization (LIN_PGO_GEN / LIN_PGO_USE)
- **codegen**: Inline RC retain/release ops; non-atomic hot path
- **ir**: Elide provably-redundant is-T / null checks (CK.2)
- **ir**: Devirtualize bare-fn combinator callbacks (path-8-B) [rebased]
- **ir**: Wave C lowerer — direct dispatch for find/some/every bare-fn predicates
- **ir**: Inline entries(map, f) over Type::Map via direct slot-walk loop
- **codegen**: Alwaysinline box/dispatch shims + hoist mid-body allocas to entry block
- **codegen**: CK.1 bounds-check elision + IRCE for range-for flat reads
- **ir**: Generalize CallbackDevirt to all callback combinators (CL.3)
- **codegen**: Inline lin_map_get first-probe fast path for string-keyed maps
- **ir**: Box/unbox cancellation peephole pass (RT.2b)
- **ir**: CL.4 LSS v1 — inline stored capturing-lambda callbacks at combinator sites
- **codegen**: VA.1 CPR — flat-union return ABI for scalar-or-null functions
- **codegen**: BL.1 bitcode-runtime merge pass (LIN_BC_RUNTIME=1)
- **ir**: Inline zero-arg while(() => Boolean) into a direct loop
- **runtime**: Cache FNV-1a hash in LinString header; codegen loads it directly
- **reccpr**: `is T` on T|Null NullableRecord uses ptr-null check
- **ir**: RC-ELIDE PATH-2 — suppress sealed-elem materialization for view-only block bindings
- **map**: SwissTable ctrl-byte layout for LinMap probe
- **csv**: Eliminate per-field from_utf8_lossy allocation in record_to_object
- **frozen**: Immortal early-out for retain_sealed_payload_fields
- **codegen**: Eliminate dead lin_map_get from sealed-array elem materialization
- **ir**: Extend SealedArrayFieldGet to heap fields in sealed arrays
- **csv**: Eliminate per-row round-trip and intern header keys in recordRows
- **codegen**: Const-offset TAG_RECORD reads in sealed_project_from (Stage 2)
- **runtime**: Lazy nested sealed reads (TAG_RECORD) — stop materializing records into maps (Stage 3)
- **runtime**: 0xFE element read -> TAG_RECORD + DELETE materialize_*_to_map family (Stage 4c) — record->map conversion no longer exists
- **csv**: Column projection in recordRows — skip unused columns
- **ir**: Redundant-read elimination for Index/FieldGet (escape-gated CSE)
- **stdlib**: Three stdlib perf/correctness fixes (unique scalar, sliding O(w), at codepoint)
- **codegen**: Structural LLVM memory-effect attributes for runtime functions
- **ir**: Harden redundant-read CSE pass + add LIN_NO_CSE gate + benchmark
- **runtime**: Intern CSV field strings for pointer-identity map keys (spike)
- **rc-elide**: Elide CloneBox/Release pairs for read-only union map-get results
- **clos2**: Devirt heap-accumulator reduce — inline capturing-lambda reduce with Map/Object acc
- **intunion**: Pure-IntLit-union sealed scalar — DayOfWeek seals RouteScanner
- **codegen**: Inline 0xFD pointer-spine load in sealed_array_materialize_elem
- **raptor**: Thread Frozen<T> through scanner — strided trip/stopTime reads (value-layout Stage 1)
- **ir**: PATH-1 packed-view for some/every over sealed-record arrays
- **codegen**: Eliminate box/unbox cycle in sproj TAG_RECORD arm — −42% RAPTOR PREP
- **ir**: Fuse range(a,b,step).for(f) to a native i32 counter loop
- Perf(ir) devirt sort comparator for sealed-record arrays via inline merge sort

Extend try_inline_scalar_sort (monomorphize) and lower_sort (combinator)
to fire for sealed-record (struct-pointer) element arrays, not just flat
numeric scalars. When sort(arr, cmp) is called with a capture-less literal
comparator over a named/sealed record array, the comparator body is now
spliced inline into the merge comparison site with no closure alloc,
no __cls_wrapb_ wrapper, and no per-comparison element boxing.

For the sealed-record path, lower_sort allocates two sealed-ptr buffers
via ArrayAllocateFilled (seeded from arr[0]), copies elements in via
IndexSet (retain-before-release, RC-safe), and merges with the inline
comparator accessing sealed struct fields as direct GEP loads.

RAPTOR PREP: -53% (2702→1276 ms/iter). The win is larger than the
closure-overhead fraction alone because the old generic std_array_sort
also boxed/unboxed each Trip pointer through the tagged-Val ABI per
comparison; the inline path eliminates that entirely.

DIGEST: group=26203913 range=773022892 journeys=139 (exact)
- Perf(codegen) const-offset GEP in TAG_RECORD projection arm (−16% PREP)

Replace lin_record_read_i64/lin_record_read_ptr_retain descriptor-walk
helpers with sealed_field_get const-offset GEP in the TAG_RECORD arm
of sealed_project_from, when the source record layout is statically known.

Adds sealed_project_from_hint(src, src_ty, target_fields, src_fields_hint)
that accepts an optional source-fields map. When Some, the TAG_RECORD arm
uses sealed_field_get (const GEP) instead of the by-name descriptor walk.
The hint is sound iff every target field exists in src_fields — verified
at codegen time via the `use_offset_path` guard.

Updated call sites that know source layout == target layout:
- boxing.rs: unbox_value + unbox_tagged_val_to_type — sealed→same-sealed
  roundtrip through the stdlib combinator boxed ABI; source IS target type.
- array.rs: sealed_array_rebuild_from_boxed — rebuilding arr_ty elem into
  itself; source fields == target fields.
- match.rs: sealed Coerce and NullableRecord projection — type safety
  guarantees source TAG_RECORD has same layout as target.
- index.rs: NullableRecord map-get hit — same type safety argument.

IR before: 282 lin_record_read_i64/ptr_retain calls in PREP IR.
IR after:  0 actual calls (only `declare` stubs remain).

PREP harness: 2684 ms/iter → 2245 ms/iter (−16%, min-3 low-load).
- **ir**: Lower string interpolation to single lin_string_build_n call
- **ir**: Fuse xs.map(f).join(sep) into single-buffer build
- Perf(ir) sink pure single-branch-used val into its branch (R3-C spike)

Adds a new TypedAST-level optimization pass `sink_pure_val` that moves
`val x = <pure expr>` bindings that are used only in one branch of a
subsequent `if` into that branch, so the expression is not computed on
the other path.

Motivating case: RAPTOR's `sortedTrips.for` callback computes
`val path = trip["stopTimes"].map(s => s["stop"])` on every trip but
uses `path` only in the `if routeStopIndex[routeId] == null then` branch
(the "new route" case, a small minority). After sinking, the map loop
and array allocation only execute when a new route is first seen.

Implementation:
- Pre-lowering TypedAST transform; RC correctness comes free because the
  lowerer emits alloc+RC fresh for the sunk expression in the branch.
- Two patterns: (1) Val trailing a block whose expr is If, (2) Val
  anywhere before an Expr(If{...}) stmt in the same block — non-contiguous
  scan, requires no mutation in intervening stmts and no use of the slot
  in stmts after the if.
- Purity gate: reads, arithmetic, pure combinator calls (map/filter over
  pure callbacks), constructors. Any unknown side-effecting call, IndexSet,
  LocalSet = impure.
- LIN_NO_SINK=1 to disable (same convention as other passes).
- Applied to both main-module and imported-module lowering paths so it
  fires inside imported for-callback bodies.

Measurements: digest EXACT (group=26203913 range=773022892 journeys=139),
ASan-clean, cargo test 0 failed (1 unrelated UDP socket test is
pre-existing flaky). PREP improvement is within noise (~1-3%) because
LLVM O2 already partially hoists the work; the pass is correct and fires
as confirmed by IR inspection.
- **ir**: Elide RC retain/release on read-only global array reads
- **codegen**: Lower sqrt to llvm.sqrt.f64 intrinsic
- **ir**: Pass non-escaping array args by borrow (no retain/release)
- **ir**: Elide bounds checks on proven-inbounds flat-scalar-array reads
- **ir**: Compile self-recursive named record types as packed sealed structs
- **ir**: Packed-view fast path for sealed-elem map.join (R4-B)
- **ir**: Fuse substring map-keys to byte-slice ops (skip per-lookup alloc)
- **ir**: Fuse get-then-set on same map key into one upsert probe
- **ir**: TBAA + noreturn on flat-array OOB paths for LICM hoisting
- **ir**: Fuse map().join() interp body directly into strbuf (R6)
- **ir**: Make [] positive-only for flat-scalar arrays, drop negative-index wrap
- **ir**: Teach bounds_elide to track arrayAllocateFilled lengths
- **raptor-bench**: Freeze load-once trips+transfers before create() — PREP ~1700→~960ms
- **ir**: Cross-module inlining of trivially-pure imported functions
- **runtime**: Mimalloc default allocator — RAPTOR LOAD 3741→2170 ms (−42%)
- **runtime**: Drop per-field intern stat thread_locals from CSV hot path
- **runtime**: Borrow CSV intern table once per row, not per field
- **runtime**: Pool Vec<u8> field buffers in CsvAssembler — ~14M alloc+free/load → reuse
- **runtime**: Bulk-scan unquoted CSV bytes with extend_from_slice
- **codegen**: Vectorize flat-scalar array loops via IndexSet bounds elision
- **raptor**: Full integer/global-array (paper) representation in node/go/rust ports
- **raptor**: Integer/global-array (paper) data model in lin-manually-typed port
- **ir**: Inline while/loop bodies that capture a packed-array-element view
- **ir**: Pair-elide — skip [k,v] pair-tuple alloc in entries() destructure callbacks
- **runtime**: Dense-array representation for integer-keyed maps
- **codegen**: Direct GEP for sealed { IntLitUnion: V } indexing
- **ir**: Stack-allocate non-escaping var cells (entry-block alloca)
- **codegen**: Alwaysinline small leaf user functions
- **codegen**: Stack-promote loop-captured non-escaping scalar var cells
- **raptor**: Dense-array interchange/scanPosition/queue + inline stopTimeIndexOf
- **raptor**: StopRoutePos parallel array — drop routeStopIndex map from the scan
- **raptor**: Hoist loop-invariant timetable reads out of getTrip/scanRoutes/scanTransfers
- **ir**: Elide RC on read-only borrowed FieldGet/Index collection results
- **raptor**: ScanRoutes tripIdx Int32 sentinel — drop union boxing in the scan loop
- **raptor**: RunsOn bind dates lookup once — halve map probes on the exception path
- **raptor**: Hoist prevArrivals/bestArrivals rows out of the scan loops

### Refactor

- **calc**: Literal discriminants, typed Step/Parsed, drop isFailure
- **report,processes**: ?? idiom, point-free maps, .map for TaskResult[]
- **raspberry-controller,event-transfers**: Combinators, typed arrays, stale comments
- **web-server**: Literal discriminants, ?? idiom, data-flow Dijkstra helpers
- **docs-site**: Is Error narrowing, typed handler, dirName→dirname, extractTitle→find
- **examples**: Fully type calc evaluator + motor literal-union channel
- **examples**: Tidy stale 'not supported' workarounds (unblocked by compiler fixes)
- **runtime**: Record_walk_fields/box_field_value primitive + descriptor-walk string.rs views (Stage 4a) — no intermediate LinMap for toString/json/keys
- **runtime**: Descriptor-walk equality + dynamic_to_map (Stage 4b-E1) — no intermediate LinMap
- **runtime**: Descriptor-walk array display/eq (Stage 4b-E2) — no intermediate LinMap
- **runtime**: Descriptor-walk IO/misc consumers (Stage 4b-E3) — no intermediate LinMap
- **raptor**: Consolidate timetable into a single Timetable struct + tidy-ups
- **raptor**: Name the id/offset types consistently in the timetable
- **raptor**: Drop redundant Int32 annotations + unnecessary toInt32/toUInt32 in the scan
- **raptor**: Drop the editorializing range/Int32 comment
- **raptor**: Drop dead gStopTimes binding + the g- prefix in scanRoutes
- **raptor**: Inline tt["routes"]/tt["routeStops"] (drop the hoisting locals)
- **raptor**: Inline the routes/stopTimes/trips array aliases in getTrip
- **raptor**: Inline the route field reads in getTrip
- **raptor**: Inline boardingPointIndex + drop tripRec in scanRoutes
- **raptor**: Drop dead stopRoutes/stopRoutesBase from Timetable (11 -> 9 fields)
- **raptor**: Tidy the algorithm factory
- **raptor**: Extract the pass-1 loop into named helpers
- **raptor**: Drop Trip object from timetable; (routeId,tripIndex) connections + flat services/tripIds
- **raptor**: Connection back to a tuple now the tuple-in-union compiler bug is fixed
- **raptor**: Production cleanup — semantic Connection aliases + flag helpers
- **raptor**: StopTimeIndexOf + (array,index) time/flag helpers; semantic Connection types
- **raptor**: Group timetable into routes/trips/stops; dense routeStopIndex
- **raptor**: Intern footpath transfers to int endpoints at build time
## [1.0.0] - 2026-06-21

### Bug Fixes

- Correct publisher ID to LinusN in package.json and release notes
- Fix stdlib tests
- Use block-form then/else in groupBy and countBy
- Retain/release balance for Function-typed params in stdlib calls
- Always rebuild mathlib.a for current platform in FFI test
- **stdlib**: Revert object.lin closures to lin_for
- Unbox TaggedVal* before using as array size in lin_array_allocate*
- Extend expr_is_owned_alloc to If/Match/Block and update phase 2 docs
- Bundle liblin_runtime.a with release binary, add unused import warnings
- **lin-ir**: Reach full IR-path parity — array/projection RC, curried partial app, rc_elide escapes
- **release**: Explicitly build lin-runtime staticlib before packaging
- **lin-ir**: More IR-import RC corners — 13/14 stdlib
- **lin-ir**: Complete IR-compiled imports — 14/14 stdlib, 128/128 integration, ASan-clean
- **lin-ir**: Top-level var accumulation in loop closures + boxed arithmetic operands
- **codegen**: Unbox boxed union operands for bitwise/shift ops
- **lin-ir**: More IR-import RC corners — 13/14 stdlib
- **lin-ir**: Complete IR-compiled imports — 14/14 stdlib, 128/128 integration, ASan-clean
- **codegen**: Release old value on concrete-rc var/global reassignment
- **codegen**: Drop Iterator from ty_is_concrete_rc to match lowerer is_rc_type
- **codegen**: Panic on undefined SSA temp instead of silent miscompile
- **runtime**: Write_lines wild-pointer read + flat-array free layout
- **rc**: Symmetric owning RC model for union (Json) var-cells/globals
- **rc**: Re-apply union-cell RC codegen onto split codegen module tree
- **check**: Restore §26 integer-literal narrowing in infer_call
- Boxed unsigned integers display/compare as unsigned
- Flat UInt32[]/UInt64[] arrays display as unsigned
- **ir**: Release discarded for-callback boxed return per iteration
- **codegen**: Sign-extend signed integers on widening coercion
- **lin-ir**: Reclaim per-iteration for/while element box (shell), fixing ~36 B/iter leak
- Box arguments to Json params in indirect (closure-value) calls
- **ir**: Free caller-owned arg-box shell after concrete-heap→union call
- **ir**: Free transient coercion box shell on LocalSet store into Json cell/global
- **runtime**: Structural deep equality for heap/nested array elements
- **lin-ir**: RC-elision double-counted releases (use-after-free)
- **lin-ir**: Match `is <binding>` arms — match unconditionally + unbox the binding
- **lin-ir**: Top-level non-function val referenced in an imported function
- **stdlib**: Concat preserves flat element type (UInt8[] etc.)
- **codegen**: Widen Float32 to Float64 (and narrow back) across all contexts
- **ir**: Transfer fresh heap-literal ownership into escaping call results
- **runtime**: Lin_array_eq heap-overflow on flat scalar arrays
- **codegen**: Uniform boxed ABI for function values (named fns, closures, partials)
- **ir**: Clone a borrowed union projection escaping as a function result
- **ir**: Materialize a top-level named fn referenced as a value (Function arg)
- **ir**: Short-circuit && and || (spec §24)
- **ir**: Own each if/match branch result; transfer block survivors to parent scope
- **lex**: Line-leading .method is a dot-chain continuation (no INDENT/DEDENT)
- **ir**: Free provably-non-escaping captured `var` cells at scope exit
- **codegen**: Object/array index-assign of a boxed-Json callback value/key
- **codegen**: Order-symmetric equality/comparison for boxed-union operands
- **ir**: Unbox boxed-Json operands for bitwise ops (& | ^ << >>)
- **runtime**: Null-safe lin_string_eq (String == null must not crash)
- **json**: Close fromJson cast-hole headline case + make is Error discriminate
- **match**: Is <ObjectType> checks required fields in expression form (ADR-050)
- **check**: Bind type params when resolving generic alias bodies
- **lex**: Treat '-' after '[' as a negative literal, not subtraction
- **closures**: Own captured values (retain on capture, release on free) — ADR-051
- **parse**: Postfix nested array types T[][] (Array of Array)
- **parse**: Multi-line tagged-union type bodies (spec §18 form)
- **check**: Push declared object/union type into match/if arms
- **check**: Honour numeric literal suffixes; large bare literals widen, not truncate
- **codegen**: ArrayAllocateFilled now fills slots (was returning all-null)
- **vscode**: Set extension icon in package.json
- **vscode**: Add extension README for marketplace Overview
- **runtime**: Concat retains copied elements — fix use-after-free on fresh values (ADR-064)
- **runtime**: Tag split() elements TAG_STR so for/map see strings
- **docs**: Prefix links/assets with LIN_DOCS_BASE for project Pages subpath
- **codegen**: Dispatch boxed-operand arithmetic on runtime tag, not Int32
- **generics**: Bind T=Json for Json args; safe import monomorphization of unbound TypeVars (Phase 6-pre)
- **lin-ir**: Retain borrowed element on filter's tagged object-array push (ADR-069 R2)
- Correct stale ADR-070 -> ADR-065 in await test comment
- **ir**: Bound combinator loops with tag-checked length for non-array Json (ADR-068 follow-up)
- **runtime**: Lin_tagged_to_string must return an owned string (UAF/double-free)
- **compile**: Detect circular imports at compile time instead of stack-overflowing
- **check**: Clean up union-if type shape surfaced by adversarial review
- **cli**: Lin check resolves imports (was silently passing import-dependent type errors)
- **fmt**: Never emit paren-less lambda outside arg position (round-trip safety)
- **runtime**: Parallel() handles already-spawned promises, not just thunks
- **check,codegen**: Two array-allocation/iterator bugs surfaced by the dijkstra benchmark
- **streams**: Re-key affine consume-check off dispatch (close linesMax/promise/close UAF holes)
- **docs-site**: Honor backslash-escaped pipes (\|) in table cells
- **parser**: Column-delimited if/else branch blocks inside parens
- **parser**: Column-delimited match arms inside parens
- **ir**: Widen int elements to float in mixed flat array literals
- **lsp**: Derive stdlib completions from file imports (no hardcoded list)
- **test**: Record test output in VSCode Test Results (appendOutput + forward user print)
- **compile**: Resolve coverage profile runtime via clang driver; surface linker stderr
- **fmt**: Preserve block-bodied bindings and stop duplicating branch comments
- **check**: Support mixed numeric families in one Number call (bug #2)
- **check**: Accept Json at a Number param (direct + projected), consistent
- **check**: Clear error for Number in binding position (not a value type)
- **lsp**: Cycle guard in pre_resolve_imports + sync stdlib list
- **runtime**: Panic-safety at FFI boundaries (broken pipe, lock poisoning)
- **parse**: No-progress guard against parser hangs + formatter preserves partial-application comma
- **lin-ir**: Sound RC elision — post-dominance for cross-block, liveness gate, intervening-retain interference
- **codegen**: Share runtime tags via lin-common; fix Float32/64 tag + UInt64 signedness
- **compile**: Import-signature-aware cache key + on-disk version stamp
- **examples**: Codec uses push-coercion for length prefix instead of signed Int32 -> UInt64 cast
- **runtime**: Pass trailing index arg to stream combinator callbacks (macOS/arm64 fault)
- **fmt**: Canonicalize docs-site/builder/markdown.lin (CI fmt --check drift)
- **lsp**: Add std/ffi to stdlib_source list (sync with compiler; fixes stdlib_modules_match_compiler)
- **lsp**: Register std/ffi in stdlib_source
- **ir**: Materialize sealed scalar records at spread / array-elem / object-field-value boundaries
- **ir**: Closure-local var reassigned in if-branch must persist past the join
- **ir**: Imported-module top-level var mutated by an exported function
- **check**: Mixed Int32*Int64 widens the Int32 operand, not the result
- **runtime**: Dynamic Json arithmetic faults on non-numeric operand (#5) + hashed-object proposal (#4b)
- **parse**: Actionable ';' diagnostic + regression test for CLI args
- **parse**: Anchor if/else branch offside on the line, not the keyword column
- **codegen**: Nested { String: T } maps — dispatch TAG_MAP on union index read/write
- **monomorphize**: Substitute TypeVar in is/match-arm pattern targets
- **check**: Empty array literal arg adopts flat-scalar param element type
- **check**: Empty object literal arg adopts Map param value type
- **raptor-bench**: Annotate evidence-free empty literals as Json
- **check**: Reject Json -> { String: T } map coercion even in trusted stdlib
- **benchmarks**: Narrow await's T|Error before arithmetic in thread_pool/async_await
- **sealed**: Route scalar-record array push to contiguous layout (heap-corruption fix)
- **ir**: Projection loads + owns value (Stage A: close UAF)
- **install**: Resolve newest stable release by default
- **check**: Widen record literal to { String: T } in nested field position
- **ir**: Release Iterator-typed values (range/combinator results leaked)
- **sealed**: Correct generic combinators over sealed-record arrays (Problem A)
- **check**: Back-infer resolved generic T into unannotated callback params
- **codegen**: Unbox Type::Map in closure-ABI wrapper (was passing TAG_MAP box through as LinMap*)
- **sealed**: Correct generic combinators over sealed-record arrays
- **ir**: Free captured-var cells for std/iter combinators (stale module gate)
- **check**: Close record field-omission soundness hole in generic calls
- **codegen**: Sealed out-of-shape field access -> Null, not panic
- **rc**: Eliminate string-interpolation transient-use leak (leak #3)
- **check,ir**: Route Json-operand arithmetic through null-safe tagged path (was unboxing missing-key Null -> crash)
- **ir**: Reclaim box shell of fresh heap value bound to Json (leak B)
- **codegen,ir**: Reclaim tagged arith/cmp/eq operand box shells (RAPTOR leak #4b)
- **ir**: Release union-typed Binary (tagged-arith) result box
- **ir**: Release fresh combinator iterable consumed by for/while in closure body (RAPTOR leak #5)
- **runtime**: Release TAG_MAP values when an object/record is freed
- **codegen**: Release prior owned param-slot value on TCO back-edge
- **check,ir**: Fix packed-array producer/consumer literal drift + extend repr::verify to all repr-consuming opcodes
- **ir**: Release tail-call body-scope temps + fix array-index fresh-box double-clone (RAPTOR scanBack ~227MB/scan leak)
- **runtime**: Retain closures stored into object fields (escaping-capture UAF)
- **runtime,codegen**: Worker takes owning ref to handler/onClose closures
- **codegen**: Free arg-box shell when call result is a non-pointer (L2)
- **ir**: Reclaim caller-owned arg-box shells; drop obsolete escape-alias (L2, L4)
- **ir**: Reclaim map/filter per-element box (L3)
- **check**: Roll back leaked nesting state on discarded speculative callback check
- **ir,codegen,runtime**: Plug boxed sealed-record-array heap-field RC leaks
- **ir**: Release-free sealed-record literal in return position
- **ir**: Release pass-through-param read-retains on TCO back-edge
- **codegen,runtime**: Json/Object value used as a typed map { String: T } hangs/corrupts
- **runtime**: Thread failed-source Error in-band through stream ops
- **ir**: Mangle Type::Object by shape to stop monomorph symbol collision
- **codegen**: Box worker/shared transfer args on static type, not is_pointer_value
- **fmt**: Emit generic type application as Name<Args>, not Name[Args]
- **ir**: Monomorphize generic union-typed args by walking into union members
- **check**: Pin generic result type-param inside record fields & union index
- **runtime**: Async thunk capturing a function value runs on a worker, not inline
- **check**: Expand Named-alias return types so mutual-recursion record returns agree on repr
- **ir,check**: Erase phantom return-only generic params instead of erroring
- **ir**: Plug sealed-record-union (Trip|Null) leaks — materialization full-release, fresh-tail-param per-iteration release, match-narrow projection
- **coverage**: Attribute monomorphized-generic coverage to the generic's source
- **ir,codegen**: Scalar Float32 return fpext + flat-array element-width coercion
- **check**: Adopt float literal at Float32 context type
- **ir**: Release per-element box in inline scalar-sort copy loop
- **ir,check**: Tail-return recursive sum literal pushdown
- **test**: Bound macOS TCP loopback accept flake with a retry
- **net**: Force accepted TCP stream to blocking mode (macOS portability)
- **vscode**: Harden lin problem matcher for ANSI codes and Windows paths
- **codegen**: Release loop-owned TCO param slots on return (Leak B)
- **codegen**: Guard TCO loop-exit release against ALL entry params (fix permuted-buffer double-free)
- **stdlib**: Plug per-element leak in generic merge sort's input copy
- **ir**: Release per-element sealed-record struct in map/for/while/reduce
- **codegen**: Release fresh-owned sealed-record-array field in sealed→Json materializer
- **parse**: Parenthesized type with postfix array suffix
- **check**: Push declared scalar width into integer/Float32-return bodies
- **codegen**: Packed-struct store for literal-key sealed-record field writes
- **codegen,ir**: Sum value materialize-to-boxed boundary correctness (unboxed-sumtype Stage 3)
- **ir**: Close untyped-object sum-store soundness hole (Stage 3)
- **codegen**: Release TCO param old-value by repr, not static type
- **ir**: No double-release of map/sum-projected arg (keep-packed {String:Expr} round-trip UAF)
- **codegen**: Release TCO loop-EXIT sum param slot by repr, not static type
- **lsp**: Use UTF-16 code units for LSP positions
- **lsp**: Make cross-file rename sound (no comment/string/shadow over-match)
- **lsp**: Poison-tolerant locks + panic-safe span slicing
- **lsp**: Update expr_binds_name to current AST arities after rebase
- **lsp**: Correct signature-help active param over comparison/lambda/string args
- **lsp**: Include polymorphic combinators in dot-completion
- **lsp**: Suppress completion inside strings and comments
- **vscode**: Harden test discovery, string escapes, and terminal quoting
- **vscode**: Make match snippet default a valid Lin record-pattern arm
- **vscode**: Soft CodeLLDB dep, F5 build timeout/identity-match, explicit VSIX packaging
- **check**: Narrow true-branch of `if x is X` to matched member for non-Json unions
- **check**: If-merge of a Json branch + a concrete branch must stay Json
- **lin-ir**: Widen sub-Int32 flat element into a branch PHI of wider int type
- **runtime**: ADR-063 — make 0xFE packed-record-array thread transfer sound (clone_sealed_array)
- **ir**: Release packed sealed array + orphaned unbox box on Json-view read
- **ir**: Route push/set into a container-stored array through the boxed path
- **codegen**: Skip width-subtyping extra fields in sealed_construct
- **ir,runtime**: Reclaim per-element box inner in for/while/reduce over heap-bearing arrays
- **codegen**: Project nested sealed-record-array field into packed buffer on push
- **ir,repr**: Classify nested sealed-record-array field reads as Packed
- **lsp**: Treat span offsets as char offsets in position conversions
- **repr**: Narrow sealed-array packability gate back to scalar+Bool (Stage 3a)
- **check**: Count type exports; fix latent bad imports CI surfaced
- **compile**: Make unclassified link-failure message honest
- **vscode**: Drop bare-prefix combinator snippets that hijack LSP dot-completion
- **lsp**: Render generic type params instead of raw inference vars
- **codegen**: Retain union element pushed into concrete heap T[]; make iter.flatMap generic
- **stdlib/object**: Type keys/values/entries param, closing the scalar hole
- **ir**: Two RC-soundness fixes for concrete values crossing the union boundary
- **ir**: Boxed-fallback cross-module generic that reads an origin global var; make random.pick/shuffled generic
- **check**: Flow-narrow across && and unbreak RAPTOR under tightened keys/values
- **lsp**: No completion in val/var binding-name position
- **lsp**: Only offer exported (non-underscore) stdlib symbols in completion
- **lsp**: Keep trailing space when merging an auto-import into an existing brace list
- **ir**: Coerce boxed combinator-result array bound to packed sealed-array annotation
- **parse**: Clear error for a val/var binding with no name
- **check**: Accurate error + hint for scalar annotation on an array literal
- **ir**: Own the inner of a caller-owned-shell box arg threaded into a self-tail-call (Trip|Null UAF)
- **ir**: Release the per-iteration index/element box in non-inline for loops
- **ir**: Gate path-6 fusion to inline-scalar element flow (bail sealed/heap sources to per-stage path)
- Make iter.for generic over its element type (typed callback)
- **ir**: Coerce numeric width when a combinator callback widens the element
- **runtime**: Tagged array write sinks blind-wrote into packed sealed (0xFE) buffers — pack via the named descriptor instead
- **parse**: Parenthesized function type in return position
- **check**: If-merge over an opaque/Json function-call result is no longer mistyped onto the other branch
- **examples**: Handle udpBind Int32|Error in raspberry-controller runController
- **compile**: Link-error details no longer truncated to only ld warnings
- **compile**: Keep indented symbol-name lines in link-error details
- **compile**: Link CoreFoundation + IOKit frameworks on macOS
- **check**: Only seal a directed record literal when its fields are gate-packable
- **ir**: Reclaim map-produced/source values in multi-stage fused chains
- **codegen**: Release TCO param-slot for heap-bearing sealed records
- **monomorphize**: Make symbol name agree with dedup key about `sealed` (F1)
- **lower**: Release orphaned box on scalar-unbox tail-call arg (leg1 leak)
- **codegen**: Unbox boxed Json to Int8/UInt8/Int16/UInt16 (inline narrow-int path)
- **codegen**: Retain borrowed heap field in sealed_construct (Trip[] UAF)
- **lower**: Skip container-insert retain on sealed->boxed array element materialize (Trip[] leak)
- **lower**: Free freshly-boxed element shells in MakeArray over Json/union array (Json[] shell leak)
- **lower**: Release sealed-record source on widen-to-union tail-call arg (Trip|Null threading leak)
- **ir**: Add TarEntry to is_union_ty/is_union_owning_ty; fix header-object leak
- **check**: Gate async thunk against TarEntry captures at user call site
- **fmt**: Keep required parens around `??` operands of tighter operators
- **ir**: Audit tar-entries intrinsics into the ownership convention table
- **bench**: Point benchTarLoad harnesses at the main checkout paths
- **test**: Resolve git conflict markers left in integration.rs by the feat/tar-loader-typed merge (33b29a8d)
- **check**: Flow-narrow index places (m[k]) through if null-tests
- **codegen**: Bare sealed records as map values — materialize boxed, never keep-packed
- **ir**: Skip transfer_into_container for push into pointer-backed sealed array
- **repr**: Seed Index dst as PackedSealedArray when result_ty is a sealed array
- **ir**: D3a closure-captured param + inferred-literal arg garbage read
- **ir**: Generic inner-function LLVM symbol collision
- **codegen**: Stage-2a UAF fixes for 0xFD sealed-record-array heap fields
- **ir**: Free per-iteration var-cells in inline loop bodies
- **ir**: Don't field-strip a record coerced into the open {} type
- **runtime**: Migrate all cold TAG_OBJECT consumers to accept TAG_RECORD (Stage 6a leg-2)
- **reset/6b-del**: Regex compile — reconstruct Error so is Error narrowing sees TAG_OBJECT
- **fs**: Remove unreachable match arm in lin_fs_write_file_bytes
- **diagnostics**: Render module-not-found errors with ariadne source spans
- **diagnostics**: Attribute import type errors to the correct source file
- **runtime**: LinMap insertion-order keys + spread/rest insertion-order iteration
- **runtime**: Tagged_to_json TAG_MAP arm: iterate in insertion order
- **check**: Clear tail-position flag for statements in bidirectional block check
- **check**: Infer ?? default against the stripped left type
- **phase3-c1**: Migrate sealed-record materializers to LinMap (TAG_MAP)
- **phase3-c2**: Transfer TAG_OBJECT values as TAG_MAP (clone_object_as_map)
- **phase3**: Code-review fixes — UAF, data-loss, is-type, server; ordering=declaration
- **reset**: Code-review fixes on object.rs deletion
- **runtime**: Map values/entries use insertion order; tune alloc + load factor
- **runtime**: Memoize heap desc + intern field-name strings in sealed materialize
- **codegen**: Harden box/unbox catch-alls against unhandled Type variants
- **runtime**: Close 3 review-found UAF/correctness gaps (A5)
- **sealed**: NKIND_FLOAT32 separate from NKIND_FLOAT64 for correct 4-byte field layout
- **lsp**: Resolve imported type aliases in annotations
- **codegen**: Tag-dispatch union FieldGet (TAG_RECORD/OBJECT/MAP)
- **vscode**: Colour `type` keyword in `export type` declarations
- **codegen**: 8-byte-align nested pointers in sealed named descriptors (macOS ld64)
- **ir**: Remove unsound container-escape allowance from 0xFE inline gate
- **ir**: Drain 3 interp-benchmark leaks (33 MB/run → 668 B residual)
- **check**: Preserve all-scalar stack-residence — gate forward-declare patch on !is_all_scalar_sealed_record
- **check**: Preserve expected field order in sealed object literals
- Check array literals against expected tuple type in return position
- **check**: Attach leaf span to unknown-type diagnostics instead of enclosing decl span
- **check,parse**: Explain bare-key record types in diagnostics
- Correct sealed-record field offsets in materialize-to-map (toBe crash)
- Preserve int key-kind for maps nested as map values
- Dispatch integer-literal-union-keyed sealed records to correct string lookup
- **check**: Only group function exports into overload sets in ModuleSignature
- **lsp**: Preserve named record type alias in Type::Object for Display/LSP
- **vscode**: FindOrCreateTestItem must search suite groups, not just file's direct children
- Check array literals against expected tuple type in return position
- Narrow-int sealed NKIND codes + Union-keyed-map compound index routing
- **tags**: Correct stale NKIND_INT32 comment (Int8/Int16 now have own codes 15/16)
- **check**: Reject Function against AnyVal wildcard; tighten stdlib signatures
- **check,runtime**: Keys/values/entries accept any-keyed map; stringify int keys (ADR-086)
- **check**: Chained nested-map index resolves inner value type, not a fresh TypeVar (ADR-087)
- **compile**: Seed exported type aliases across cyclic import SCCs
- **check,codegen,ir**: Forward-declare local recursive function-vals with union return types
- **check**: Expand forward-referenced sibling types in exported aliases
- **check**: Restore module scope after a failed top-level statement
- **parse**: Delimiter-aware top-level error recovery (ADR-080)
- **ir**: Project fresh unsealed record into NullableRecord TCO arg, not boxed map
- **codegen**: Retain/release packed record at union static type by-rc, not by-tag
- **compile**: Resolve cross-cycle map alias param type via fixpoint type-alias seeding
- **check**: Resolve imported key alias of a map type defined in an import cycle
- **check**: Check object literals against substituted union param type in generic calls
- **stdlib/iter**: 3-arg range now yields Int32[] instead of AnyVal Iterator
- **check**: Infer empty-literal init in reduce/generic calls from expected return type
- **check**: Narrowed var binding retains mutability + invalidates after assign
- **check**: || right operand narrows into function-call arguments
- **check**: Merge same-name imports from different modules into overload set
- **check**: Computed key { [expr]: v } now infers Map type and inserts at runtime
- **check/codegen**: Solve forward-declared return TypeVar when function body is checked
- **codegen**: Allocate 0xFD sealed-ptr array for Intrinsic::ArrayAlloc on sealed element types
- **codegen**: Emit $defaultN wrapper for imported fn with T|Null=null default
- **ir**: Topo-sort inner fn stmts in block lowering to fix RC crash
- **runtime**: Pack NKIND_SEALED nested sealed-record fields from boxed elements
- **runtime**: Handle 0xFF sealed arrays in sealed_array_materialize_elem and sealed_any_to_tagged
- **codegen**: Keep sealed-record arrays packed when boxed into a union slot
- **codegen**: Keep sealed-record arrays packed when boxed into a union slot
- **check**: Don't box sealed:true non-packed records (Function-field) into Named params
- **check**: Don't record a forward-declared inner fn's own slot as a self-capture
- **raptor port**: Use this route's stop count for routePathLength, not the route map size
- **raptor port**: Append to kArrivals via push (Lin array index-set doesn't auto-grow)
- **parse**: Attach else to outer if by offside column inside parens
- **codegen**: Own the union->sealed-array return coercion (bug#2 journey corruption)
- **ir**: Don't full-release a sealed record passed to a Named param (UAF)
- **check**: Capture a closure referenced only via a dot-call
- **raptor port**: SearchDay day-cap was off by one (searched maxSearchDays+1 days)
- **raptor port**: ScanRoutes must skip an unreached stop (previousArrival==0 guard)
- **raptor port**: Record calendar_dates exceptions (init inner map + numeric key)
- **ir**: Release concrete-rc arrays per-registration on a tail-call branch

### Documentation

- Add VS Code extension installation and features to README
- Always build before test to avoid stale lin binary
- Update all if examples to new then-on-condition-line syntax
- Bucket remaining IR-parity failures against later phases
- Ledger status checkpoint (103/128 on IR leg) + remaining-work breakdown
- Ledger checkpoint 2 (113/128) + root-caused remaining 15
- Ledger checkpoint 3 (114/128) — stopping point + prioritized next steps
- Ledger checkpoint 4 (124/128) + final remaining-work analysis
- Ledger checkpoint 5 (127/128 integration) + final analysis
- Ledger checkpoint 6 — 127/128, AST-IR callback ABI corner root-caused
- Note IR-path imports still use AST register_import (Milestone 2 blocker)
- Checkpoint 8 — IR-compiled imports (128/128 integration, 11/14 stdlib)
- Checkpoint 8 — IR-compiled imports (128/128 integration, 11/14 stdlib)
- Delete IR_PARITY_LEDGER.md (parity reached, milestone complete)
- Add Lin-built documentation site generator and content
- Mark ARCHITECTURE_CLEANUP Phases 0-4 complete
- **COMPILER**: Update for IR-only backend + codegen module tree
- Use idiomatic dot-syntax in std/test toString example
- Bash installer, JSON-pipeline hero snippet, Lin-Language/Lin rename
- **spec**: Correct is/has semantics for object types (ADR-054)
- Backfill ADRs 056-059 for shipped low-level decisions; tick stale TODOs
- TEST_UTILITIES.md — std/test gaps + mocking proposals from the examples pass
- Drop TEST_UTILITIES.md from the branch (findings shared separately)
- Lead README with feature-oriented positioning
- **stdlib**: Correct STDLIB.md to match the actual stdlib exports
- **site**: Refresh content for current master, rewrite builder as markdown→JSON→HTML
- **site**: Two-column hero with feature list + tabbed code examples
- Fix partial application syntax (trailing comma) and default params
- Add optional/default parameters section to Functions tutorial
- Add generics coverage (generic functions, variance, precedence)
- **site**: Add Threading and HTTP hero tabs
- **site**: Http hero tab — add GET request, pattern-match the server
- Add Generics and HTTP & Web tutorials
- **ADR-068**: Correct perf claim — neutral at -O2, not 1.64x (debug-build artifact)
- Add Arrays section to the Values & Types tutorial
- Fixed-length array types now work — drop the caveat
- Document await's T|Error enforcement (§32.2.2, ADR-070)
- **ADR**: Consolidate DECISIONS.md (70 headers -> 50) and repoint cross-references
- **ADR**: Repoint stray ADR-068 ref to ADR-069 (post-merge consolidation)
- Align fallible-stdlib error shape with canonical Error value
- Holistic spec rewrite (restructure + correct to match impl), remove stdlib index
- Remap spec §refs in TODO/ASYNC_DESIGN/MEMORY_MANAGEMENT/README to new numbering
- **examples**: Fix stale test-file names in calc/codec/config READMEs
- **streams**: Design brief for Stream<T> feature
- **streams**: Final status summary in STREAMS_PROGRESS.md
- **iter**: Record Stage 1 verification + length/push wart in tracker
- **iter**: Record Stage 2 verification + take double-impl reconciliation TODO
- **iter**: Stage 6 code-side verification (flat-producer + affine + final sweep)
- Update CLAUDE.md stdlib list + combinator home (std/iter, std/stream)
- **streams**: Add ADR-073 (affine resource types + move-transfer) and ADR-074 (Stream vs Iterator + for/terminal error semantics)
- **streams**: Add SPECIFICATION.md §27.9 Streams; repoint §27.9->§27.10 cross-refs
- **streams**: Document std/stream module in STDLIB.md (index + functions + reference)
- **iter**: ADR-075 unified iterable combinators via receiver dispatch (std/iter)
- **iter**: STDLIB std/iter module + revise array/stream sections
- **iter**: SPECIFICATION receiver-dispatched combinators (§18.7) + cross-refs
- **iter**: Fix std/bytes example to import for from std/iter
- **iter**: Fix headline-win example (drop import, avoid at-Null in callback)
- **iter**: Fix EXAMPLE.md combinator import (std/array -> std/iter)
- **site**: Add std/iter + std/stream pages, migrate combinator imports, nav
- Format multi-stage stream/combinator chains as multi-line (idiomatic style)
- **site**: Migrate combinator imports in homepage examples to std/iter
- Rewrite stream lifetime/promise/close prose for end users (drop fd/RC/affine jargon)
- **docs-site**: Add std/compress and std/archive pages + nav entries
- **ADR-078**: Reject the Rust->Lin stdlib migration on pilot evidence
- **imports**: Correct ADR-078 cyclic-import inference limitation + characterize gap
- **style**: Use dot-application in running-code examples
- **site**: Sync stdlib API docs with updated signatures
- Sealed records design proposal
- **raptor**: Correct LIN_ISSUES #7 — multi-line if/else unparseable inside parens
- **raptor**: LIN_ISSUES #7 is one parser bug, not a formatter bug
- **proposals**: Add agent implementation brief for O(1) Json key lookup (#4b)
- **proposals**: Typed map / index-signature type ({ String: T } / Map<K,V>)
- **proposals**: Lock in Option A (index-signature { String: T }) for typed maps
- **proposals**: Stdlib Json typing audit — 145 sigs classified into 5 fix categories
- **decisions**: Record hashed Json object side-index as ADR-081; retire implemented proposals
- Remove shipped Category 1 from Json audit; sync docs-site stdlib signatures
- ADR-082 sealed records + SPECIFICATION §5.9.1; retire design doc
- Retire typed-map-index-signature proposal (shipped as ADR-082)
- Renumber sealed-records ADR 082→083 (master landed its own ADR-082)
- **examples**: Inline match in map callbacks; drop obsolete ADR-004/014 workaround
- **ADR-069**: Correct stale R1 note — inline match in combinator parens is supported
- **audit**: Record generic-callback gap + Category 3 partial status
- Retire stdlib-json-typing-audit.md (Categories 1-3 shipped); fix stale readFile mock sig
- **stdlib**: Clarify why keys/values/entries stay Json (rule now enforced, not a workaround)
- **proposals**: Root-cause the projection-aliasing UAF (interior pointer dangles on container grow)
- **changelog**: Mirror release notes to docs-site
- Record release automation in ADR-087 and CLAUDE.md
- Rationalise and renumber ADRs contiguously (ADR-001..060)
- **ir**: Document the string-interpolation transient-use leak in lower_string_interp
- **raptor**: Refresh benchmark results after hashed-map migration
- Representation-inference pass design blueprint (working reference)
- Fold repr-pass design into ADR-062, add spec note, delete design doc (Part E)
- Unboxed sum-type design blueprint (working reference for the build)
- **event**: Document std/event in STDLIB.md and docs-site
- **tutorials**: Add Streaming I/O (13) and Events (14) tutorials
- Repoint testing/mocking docs from deleted examples/dijkstra to web-server; fix lin-engineer wordcount->report/frequency ref; rm empty codec dir
- Add stdlib expansion proposals + build brief
- **sumtype**: Record Stage 3+4 results + ADR-064 (keep-packed via TAG_SUMNODE, measured interp win)
- **lsp**: Document why extract_exports omits var/type exports (FIX 5 skipped)
- **vscode**: Note Phase 3 auto-renders Lin locals via pointer cascade
- **raptor**: Mark the typed-map-as-Json TAG_MAP index bug as FIXED (0819c17)
- Generate stdlib docs-site from .lin doc comments + migrate prose into source
- Remove implemented stdlib proposal specs + agent briefs
- **proposals**: Correct path-3 H8 — borrow-ABI prototype is UNSOUND, not 'sound/~1.5×'
- **proposals**: Drop userland-language-change options; the seal/hash distinction is already syntactic
- **stdlib**: Readability rewrite + type tar/stream surfaces; fence docs code; compact<T>
- **proposals**: Add path-4 whole-program region inference
- **proposals**: Record implementation findings for path-0/1/3
- **proposals**: Add branch/commit references to path-0/1/3 findings
- **proposals**: Record path-0/2/3 corroborating findings (from agent run)
- **proposals**: Add the exact packed-iteration microbench + repro recipe to path-1 findings
- **proposals**: Path-7 (tracing GC, demoted/bounded by ceiling test) + path-8 (make functions free: 4-tier call-cost demolition)
- **proposals**: Retrospective — "de-Json-ing" is two levers (dict→Map vs record→packed)
- **path-8**: Fold in Tier-1 bitcode spike result — Tier 1 alone buys <2% (consumer stays opaque); Tier 2 leads, Tier 1 is the finishing pass
- Type aliases resolving to String are valid map keys
- **path-8**: Reconcile with RAPTOR profile — Json reads = 631M linear scans (interp=calls, RAPTOR=repr; partial typing regresses 13%; fix is end-to-end packed)
- **site**: Add object-types section — sealed records, hashmap types, aliased keys
- **proposals**: RAPTOR profile findings — falsify path-5 premise, complete path-8 cost map, add path-9 (end-to-end packed records, a Path-1 continuation)
- Docs
- Correct §5.9.1 — heap-field sealed records now pack (String/Array/Map/nested)
- **proposals**: Execution plan for path-7 (GC, one measurement then revive/retire) + path-8 (call-cost tiers, post-inplace-fusion-merge gaps)
- **path-7**: CLOSED-NEGATIVE — no workload is alloc-bound (LIN_NO_RC ceiling = ~0% everywhere incl RAPTOR's 0.039 retention); GC retired, levers are path-8/path-9
- **stdlib**: Readability pass + fix generator HOF-signature truncation
- **path-8,path-9**: Verified findings + branch refs — Step 8.1 record fusion ~2.3x (perf/path8-step1-record-fusion); 9C seal-propagation fixes live 7/0 corruption (perf/path9c-seal-propagation); 9-A String packing blocker fixed, linear-scan->const-offset verified (perf/path9a-widen-on-9c); stale prereq-stack status corrected
- **path-8,path-9**: 2nd-line findings — Tier-3 devirt DEAD END; 9D end-to-end MEASURED regresses (map-value seam); 9C face-2-vs-seal-prop reconciled (use face-2, combination unsound)
- **proposals**: Add paths 10-14 — the foundations strategy
- **proposals**: Restructure paths 10-14 into two self-contained adventures
- **raptor**: Mark LIN_ISSUES #1-#4 FIXED (verified 2026-06-10), flag file as historical
- **raptor**: Drop stale LIN_ISSUES references in loader comments
- **path-9**: Agent-1 findings — packing thesis CLOSED-NEGATIVE (net PREP regression, fix-for-a-fix chain); 3 salvaged standalone wins (8.1 fusion ~2.3x, 9C corruption fix, map-value direct-index ~1.55x) with branch refs
- **path-9**: Agent-2 findings — completing-RAPTOR A/B ANSWERS agent-1's open question, CLOSED-NEGATIVE confirmed by 2nd independent line
- **path-9**: Agent-3 findings — orchestrated line confirms CLOSED-NEGATIVE (3rd independent agreement) + TCO pass-through seam
- **path-9**: CONCLUSION — CLOSED-NEGATIVE (3 lines agree ~1.8x slower); salvage merged, packing chain retired
- **rc**: Rewrite MEMORY_MANAGEMENT around the live LinIR pipeline
- Add PERFORMANCE.md — measured perf characteristics + path-n learnings
- Delete path-* perf proposals (distilled into PERFORMANCE.md §5)
- **adr**: Audit — annotate ADR-044/062/063 for this session's repr/inline changes
- **adr**: Add ADR-065 — ownership-as-a-fact, one combinator loop emitter, flatMap fusion, lambda-set devirt
- **perf**: Pin the typed-RAPTOR ~2x seam (Trip|Null union scan) + note leak-free
- **agent**: Teach lin-engineer the ?? operator + baked-in optional chaining (kill match-is-Null default chains)
- **agent**: Flag the calc example's Json as the anti-pattern, not the style to copy
- **archive**: Fix entries-close doc; add body().promise() warning and ADR note
- **adr**: ADR-067 — heap-field discriminated SumNodes (landed) + the T|Null repr frontier (sound path = tagged nullable-SumNode; raw-pointer retired)
- **perf**: Update typed-vs-Json RAPTOR with de-materialization results
- Design doc + staged plan — the representation reset (records as value types, dissolve LinObject, Json->Any)
- Split representation vs semantics axes; choose reference semantics
- Pin Stage-0 decisions (D1-D8) from design review
- Implement-then-document ordering (spec follows the code, not before)
- Detailed implementation breakdown + second review round folded in
- Branch policy — reset stages land on reset/main; master never regresses
- Status header — Stages 0-1 done, Stage 2 in progress, map-value seam direction decided
- **reset**: Resequence Stage 3 (unions) to execute last, after Stage 6
- **reset**: Keystone-first plan — execution order 0→1→2→6a→3→4→5→6b
- **reset**: FromJson parses to a normal record, not a dictionary (Linus)
- **reset**: As-built status + honest call-axis verdict; architecture-complete at parity
- **reset**: ADR-069 — representation reset as-built; supersede ADR-062
- **reset**: SPECIFICATION.md as-built — AnyVal (née Json) + type-determined record repr
- Update stale ADR-062 references to ADR-069 post-reset
- **check**: Update intrinsics.rs comments Json→AnyVal post-reset
- **check**: Update remaining Json→AnyVal in checker helper comments
- FINDINGS.md for Explore E cleanup sweep
- **proposal**: Numeric-key (sparse Int) hashmaps + structural-key follow-on
- **spec**: SPECIFICATION.md §5.1.1 — numeric {Int:T} map keys
- Consolidate the representation-reset + numeric-key docs
- Rename Json type to AnyVal across all docs
- **site**: Rename Json -> AnyVal throughout docs-site source
- Post-reset quality/perf/cleanup plan + Wave A/J landing status
- Fix stale ownership_verify comment, ADR-069 as-built addendum, CLAUDE.md monomorphizer note
- **todo**: Add Wave M — investigate 25GB RSS vs Node 2-4GB
- **todo**: Wave M root cause — 265M live allocs (~100x amplification), allocator ruled out
- **todo**: Wave R measured findings (interning ruled out, contiguous=Node-matched, cache vs SMI) + new areas
- **todo**: Mark Waves A/J/A4/B done up top — only Wave R + #8 + B2 open
- **todo**: Check off all completed items [x] (Wave A/J/B/M); open = Wave R + #8 + B2
- **todo**: Sequence remaining work (Phase R0 parallel / R1 serial) + 9 additional areas to explore
- Arena-allocator feasibility investigation (~17%/4GB, ~0% speed; representation is the headline)
- **todo**: Restore 0xFE inline as priority; LinMap=15GB headline + INITIAL_CAP -1.4GB; note J4 incomplete (Json in test crates) + workspace-test lesson
- Peak-memory finding (maps=76% are materialized records), Wave-R lane status, arena + interp call-axis design docs
- **todo**: 0xFE (lane F) merged to master c2f77121
- **todo**: Value-unbox (#16) merged a63e9603 with churn-fix
- **todo**: Interp leak investigation (34MB/1.49M allocs/run, pre-existing) + agent
- **todo**: SMI is inert (box never emits immediates); enabling for real on feat/enable-smi
- **todo**: SMI enabled+working behind flag a1ba97cb; toggle-removal in progress
- **todo**: Interp leak fix merged 05140712; SMI toggle-removal blocked on guard whack-a-mole (leave flagged)
- **todo**: Clean up — drop merged Wave A/J/B detail + stale Wave R notes; concise current-state
- **todo**: SMI dropped (51febe63, on reference/smi); explore lane results (arena/interpd/columnar/sso)
- PERFORMANCE.md §5.7 (2026-06 memory+interp deep-dive: what worked, sound-but-0%, SMI round-trip, freeze direction) + correct §4 map attribution; TODO cleanup (drop header-compaction/B2/#8/Option-D, freeze is the primary lever)
- **todo**: Freeze-repack (46cc61f7) + columnar (20876032) merged + verified
- Fold design-* + investigation-arena + perf TODO into PERFORMANCE.md §5.7; delete them
- **async**: Clarify why parallel's tasks stays AnyVal (heterogeneous thunk-or-promise array, exempt from Function rejection)
- ADR-086/087, stdlib keys any-map test, integration tests for both bugs
- Document while(() => Boolean) in tutorial + lin-engineer agent
- **site**: Restructure into Learn/Guides/Reference split + fill recent-feature gaps
- **site**: Lead homepage with dot application; rework Why-Lin bullets
- Add utility-types reference page to docs-site
- Compiler coherence consolidation proposal + to-do list
- **coherence**: Mark Phase-0 landed (RC verifier, RAPTOR corpus+CI, capture dedup)
- **coherence**: Phase 1 (Cluster 3) DONE + RC verifier promoted to strict CI gate

### Features

- Change if syntax — then at end of condition line, else at if level
- Change if syntax — then at end of condition line, else at if level
- Error on old-style indented then in if expressions
- Add lin fmt source formatter with LSP integration
- **stdlib**: Redesign std/fs API with Unix-style naming and new operations
- **lang**: Bitwise operators & | ^ << >> and unary ~
- **lang**: Unboxed flat arrays for small int types + byte literals
- **coverage**: Multi-region line/branch coverage on the LinIR path
- **stdlib**: Std/net — UDP and TCP sockets (Milestone 21 Layer 2)
- **stdlib**: Std/proc + std/tty (Milestone 21 Layer 3)
- **stdlib**: Std/time.sleepMicros + std/signal.waitSignal (Milestone 21 Layer 4)
- **parse**: Line-leading [ / ( starts a new statement in inline bodies
- **async**: Phase 0-1 — fault isolation foundation + ADR-042
- **async**: Phase 2 — real async/await on OS threads (spawn-per-call)
- **async**: Phase 3 — parallel + real race/timeout/retry combinators
- **async**: Phase 4 — real bounded ThreadPool + poolAsync
- **async**: Phase 5 — real Worker (long-lived thread + mailbox)
- **async**: Phase 6 — Shared<T> opt-in shared mutable state
- **async**: Phase 7 — Frozen<T> opt-in shared read-only state
- **async**: Phase 8 — hardening, TSan leg, docs
- **async**: Close §32.2.3 nested-promise flatten + §32.2.2 Error type / is Error
- **lang**: Add prefix logical-not operator !
- **check**: Shared<T> accessor-only enforcement (Type::Shared variant)
- **json**: FromJson type-directed decode + close Json->concrete cast hole (ADR-046/047)
- **http**: Real serve intrinsic + fix imported-fn-as-value lowering
- **check**: Singleton string-literal types (ADR-051)
- **check**: Imported types usable in type position
- **json**: FromJson validates string-literal field values (ADR-052)
- **vscode**: Expose bundled lin on PATH
- **is**: Deep type validation for is <ObjectType> (ADR-053)
- **generics**: Monomorphized generic function values (Phase 0)
- **stdlib**: Consolidate std/proc into std/process (batch + streaming)
- **generics**: Harden single-module monomorphization (Phase 3.5)
- **stdlib**: Implement std/time format, fromIso, parse
- **generics**: Element-type-aware flat array write path (Phase 4.5)
- **generics**: Phase 4.5b — flow-type intermediate alloc element type for flat arrays
- **stdlib**: Genericize array at/set/indexOf to <T>(T[], …) (Phase 6, ADR-067)
- **async**: Enforce Error handling at await via T | Error (§32.2.2, ADR-065)
- Implement fixed-length array types ([T1, T2, ...], spec §8.3)
- **test**: Replace-based import mocking (ADR-071)
- **test**: WithFixture + report lifecycle helpers, testing docs (ADR-071)
- **stdlib**: Add std/yaml and std/jq modules
- Safe array.at + null-spread no-op; fix union-if type collapse
- **template**: Replace ${} substituter with minijinja + add layout system
- **streams**: Stage 1 — Type::Stream plumbing
- **streams**: Stage 2 — TAG_STREAM, LinStream, RC finalizer, lin_stream_read/close
- **streams**: Stage 3 — fs.openRead + file read backend + codegen dispatch
- **streams**: Stage 4 — std/stream adapters, sink, .drain()
- **streams**: Stage 5 — unify sources, .for(fn), must-use warning (sync-core checkpoint)
- **streams**: Stage 6 — affine use-after-move check + placement restriction
- **streams**: Stage 7 — CAP_MOVE resource handoff across the closure-env transfer ABI
- **streams**: Stage 8 — .promise() true-threaded driver + transform fault isolation
- **streams**: Cap lines() partial-line buffer (bounded-buffer backpressure guard)
- **streams**: Configurable lines() cap via linesMax(s, n)
- **iter**: Receiver-dependent combinator return typing (stream-aware)
- **iter**: Lazy stream backends + terminals; consolidate std/stream exports
- **docs-site**: GFM table support in the markdown builder
- **stdlib**: Std/compress streaming codecs + raw writeStream/writeLines split
- **stdlib**: Std/archive tar splitting (untar/manifest/files) + tar.gz example
- **fmt**: Opt-in column alignment for match arms and trailing comments
- **test**: JSON reporter mode for lin test
- **vscode**: Test Explorer integration + docs for --reporter json
- **stdlib**: ToJson recursive value serializer
- **test**: Versioned NDJSON schema + contract test
- **test**: Per-test timing in json reporter
- **test**: --filter-test to run individual tests by name
- **vscode**: Coverage run profile via lcov
- **imports**: Support cyclic imports via SCC type-checking
- **string**: Substring negative indices + optional end (default length)
- **check**: Number as a numerically-bounded monomorphized generic (ADR-018 reversed)
- **check**: Nested Number support — Number[] and combinator callbacks (bug #4)
- **stdlib**: Negative indices + default args across string/array
- Optional index parameter for iterator combinators
- **ffi**: Richer foreign imports — Ptr handles, $ORIGIN rpath, std/ffi raw-memory + real SDL3 examples
- **ffi**: MacOS @loader_path rpath + install_name fixup for vendored dylibs
- **check**: Stage 0.5 sealed-records — carry inert sealed marker through resolution
- **sealed**: Stage 2 — heap-field sealed records (String/Array/nested)
- **stdlib**: Make std/array.sort stable (merge sort), replacing quicksort
- **sealed**: Stage 3 — arrays of sealed scalar records (contiguous, unboxed)
- **stdlib**: Category 1 — element generics for std/array + std/iter collection ops
- **types**: Typed index-signature object type `{ String: T }` (ADR-082)
- **map**: Unbox flat-scalar values for { String: T } (ADR-082 follow-up)
- **sealed**: Stage 4 stack-alloc + RC-emission suppression (the records win)
- **stdlib**: Category 2 — type std/object map producers + groupBy/countBy over { String: T }
- **check**: Flow-narrow T | Null complement on null-test guards
- **stdlib**: Defaulted accessors object.get + array.atOr; use in RAPTOR
- **stdlib**: Make push/append/prepend generic <T>(arr: T[], item: T)
- **check**: Require a type annotation for an evidence-free empty collection literal
- **stdlib**: Generic push/append/prepend <T>(arr: T[], item: T) — close element-type hole
- **stdlib**: Generic <T> sort/sortBy/minBy/maxBy callbacks
- **stdlib**: Unify array.at/atOr and object.get into one T|D accessor
- **check**: Generalize flow-narrowing to any is-arm complement
- **check**: Enforce lin_* intrinsics are stdlib-only (ADR-086)
- **version**: Adopt single workspace version 1.0.0
- **types**: Record intersection & (ADR-061)
- **ir**: Representation-inference pass repr.rs as Stage-2 side-table observer
- **ir,codegen**: Stage 3 — codegen trusts func.repr at DECIDE/ASSUME sites
- **ir,codegen**: Stage 4 — BoxKeepPacked/UnboxKeepPacked + keep-packed Map round-trip
- **codegen**: Part C (partial) — IndexSet RHS + Release dispatched on func.repr
- **check**: Stage 0 unboxed-sumtype checker prereqs (gaps 2 & 3)
- **runtime,ir,codegen**: Unboxed-sumtype Stage 1 foundation (SumNode repr, gated INERT)
- **examples**: Fold streams/wordcount/indexed into report
- **ir,codegen**: Unboxed-sumtype Stage 1 LIVE — pack non-recursive scalar sum types end-to-end
- **stdlib**: Add std/event — typed event emitters (async worker + sync bus)
- **examples**: Fold codec into raspberry-controller (TLV telemetry + bit helpers)
- **lsp**: Add references, documentSymbol, documentHighlight, rename
- **lsp,check**: Record def_span for val/var/destructuring bindings
- **lsp**: Inlay type hints for inferred bindings
- **lsp**: Type-aware semantic tokens (full document)
- **lsp**: Signature help inside call argument lists
- **lsp**: Quick-fix code actions for unused imports and did-you-mean
- **lsp**: Cross-file references, rename, and workspace symbols (Tier 3)
- **vscode**: Enable inlay hints and semantic highlighting by default for .lin
- **examples**: Fold matrix+ffi into sdl
- **lsp**: Codelens run-test on test declarations
- **lsp**: Folding ranges and selection ranges
- **lsp**: Document links on import paths
- **lsp**: Auto-import quick-fix and import-path completion
- **lsp**: Signature help shows parameter names
- **vscode**: Add snippets, file icons, and getting-started walkthrough media
- **vscode**: Wire menus, tasks, problem matcher, walkthrough, snippets, file icon, runTest CodeLens command
- **lex,parse**: Make `from` a contextual keyword
- **examples**: Fold config+dijkstra into web-server (maps/routing service)
- **ir,codegen,runtime**: Unboxed-sumtype Stage 2 — recursive sum types pack as unboxed SumNodes
- **lsp**: Re-check open dependents when an imported file changes
- **parse**: Add additive full_span to compound Expr nodes
- **lsp**: AST-precise folding and selection ranges via full_span
- **codegen,runtime**: Keep-packed sum value through record fields (TAG_SUMNODE)
- **runtime,codegen**: ADR-063 Stage 3b mechanism (i) — named-descriptor materialize-on-read for 0xFE sealed arrays
- **lsp**: Cross-file goto-definition for imported symbols
- **ir**: Thread source spans to instructions
- **codegen**: Emit DWARF line tables under --debug
- **compile**: Wire --debug through the pipeline
- **cli**: Add --debug/-g build flag
- **vscode**: Lin debug configuration via CodeLLDB
- **vscode**: Lldb pretty-printers for Lin runtime values
- **check**: Thread var binding name into TypedStmt::Var for DWARF locals
- **ir**: Add DebugDeclare instruction carrying binding names
- **codegen**: Emit DILocalVariable for Lin locals under --debug
- **repr**: Widen sealed-array packability gate to String (ADR-063 Stage 3b)
- **repr**: Widen sealed-array packability gate to Array fields (ADR-063 Stage 3b)
- **repr**: Widen sealed-array packability gate to nested sealed-record fields (ADR-063 Stage 3b)
- **lsp**: Extract and render JSDoc-like doc comments
- **lsp**: Show doc comments in hover, completion, signature help
- **sealed**: Add KIND_MAP/NKIND_MAP heap-field kind for { String: T } map fields
- **std/string**: Add O(1) lengthBytes; use it to drop csv's re-declared string intrinsics
- **check**: Actionable errors for bad imports and missing modules
- **lsp**: Offer unimported stdlib combinators in dot-completion with auto-import
- **generics**: Generic reduce over heap elements + tuple-literal inference; type min/max/fromEntries
- **lsp**: Classify completion cursor context + collect in-scope binders
- **lsp**: Gate completion sources by cursor context + offer unreferenced binders
- **stdlib/array**: Make sum/product generic (<T>(arr: T[]): T)
- **lsp**: Insert parens and place cursor when completing a function
- **types**: Allow type aliases that resolve to String as map keys
- **lsp**: Type-match receiver against first param in dot-completion
- **lsp**: Offer unimported userland exports with auto-import
- **lsp**: Match tuple-args receiver against leading params in dot-completion
- **check**: Record lambda parameter types in span_type_map for inlay hints
- **lsp**: Inlay type hints on unannotated lambda parameters
- **vscode**: Granular lin.inlayHints settings gating variable/parameter hints
- **stdlib**: Tighten 5 mis-typed Json returns to their real shapes
- **stdlib**: Type http fetch + fs stat returns to their real shapes
- **stdlib**: Type net + fs content-function returns to their real X|Error shapes
- **stdlib**: Type fs + csv options bags as records with | Null optional fields
- **stdlib**: Type process + stream X|Error returns to their real shapes
- **stdlib**: Type crypto.newHasher, template render, fs.readChunk to real shapes
- **stdlib**: Type io.readLine/prompt as String | Null (EOF)
- **stdlib**: Type parse-result returns as Json | Error; fix docs-builder render narrowing
- **stdlib**: Make Shared<T> a properly-typed generic opaque handle
- **async**: First-class Promise<T> opaque handle type
- **stdlib**: Make sortBy/searchBy/dedupBy key-extractor callbacks generic over key type K
- **lang**: Add null-coalescing operator `??` (ADR-065)
- **check**: Symmetric seal propagation for nested sealed-record(-array) fields
- **check**: Lambda-set metadata on Type::Function + LIN_LAMBDA_STATS census
- **lin-ir**: Port leg1 ownership conventions + shadow-mode verifier onto master
- **archive**: Add composable TarEntry handles — entries/header/body API
- **bench**: Port RAPTOR GTFS loader to tar.gz nested streaming (gtfsLoaderTar)
- **bench**: Tar.gz streaming loader for the typed RAPTOR port
- **repr**: Stage-1 sealed-record arrays — pointer-backed share-on-push (0xFD)
- **ir**: D3a anon-structural param monomorphisation — share-on-pass for packed records
- **ir**: D3b anon-structural non-param slot project-copy
- **ir**: D3b return + closure-boundary + full slot test coverage
- **check**: Total literal-key index + literal-union refinement
- **repr**: Stage-2a — heap-field record arrays pointer-backed (0xFD) + map-value seam fix
- **ir**: D3 cross-module anon-structural-param monomorphisation
- **check**: { LiteralUnion: V } index-signature expands to a fixed record
- **check**: Narrow null-tested compound index places + reject non-String map keys on read
- **check**: Index/field assignment evaluates to the assigned value
- **runtime**: Introduce TAG_RECORD (Stage 6a leg 1) — sealed-struct-by-pointer in dynamic slots
- **runtime**: Stage 6a leg-3 — fromJson builds TAG_RECORD, not LinObject
- **ir,codegen**: Stage 7 NullableRecord — T|Null sealed records as nullable pointers
- **ir,runtime**: Stage 4 — RC traffic measurement + rc_elide coverage fix
- **stdlib**: Add integer-limit constants (MAX_UINT32, MIN_INT8, …) to std/number
- **reset**: Rename the dynamic top type Json -> AnyVal (Stage 6b, part 1)
- **reset/6b-linobj**: Convert process ExecResult producer to LinMap
- **reset/6b-linobj**: Convert url parse-result producer to LinMap
- **reset/6b-linobj**: Convert server route-params and request producers to LinMap
- **reset/6b-linobj**: Convert regex named-captures sub-map to LinMap
- **reset/6b-del**: Leg1 — TAG_MAP dual-dispatch in has_field/validate/union_get
- **reset/6b-del**: Leg2 fs — make_filestat/make_error → LinMap + stat/lstat reconstruct
- **reset/6b-del**: Leg2 os — lin_os_mem_info → LinMap + memInfo reconstruct
- **reset/6b-del**: Leg2 net — make_len_addr_port/make_fd_addr_port → LinMap + reconstruct
- **reset/6b-del**: Leg2 time — lin_time_components → LinMap + components reconstruct
- **reset/6b-del**: Leg2 stream — make_meta_object/FilesSource/record_to_object → LinMap + update unit tests
- **reset/6b-del**: Leg2 http — make_response_object/make_error_object → LinMap + fetch/fetchWith/postJson reconstruct
- **reset/6b-del**: Leg2 async_rt — make_error_tagged → LinMap + is_error_value handles TAG_MAP
- **reset/6b-del**: Leg3 env — lin_env_environ → LinMap (genuine dict, no reconstruction needed)
- **reset/6b-del**: Leg1 addendum — lin_union_force_to_object TAG_MAP arm (missed from Leg1 commit)
- **check**: Type::Map{key,value} + Int key resolution
- **runtime**: LinMap key_kind + int hash/eq + lin_map_get_int/set_int
- **test**: Add {Int32: T} numeric-key map integration tests + example
- **check**: Type::IntLit integer literal union type
- **examples**: Int-lit-types example + integration tests
- **check**: Infer int-map literal { 1: v, -1: w } as { Int32: T }
- **codegen**: Dispatch lin_map_set_int for integer-keyed map literals
- **runtime**: LinMap parity ops for LinObject deletion (Stage 6b phase 1)
- **codegen**: Track A concrete open-object flip LinObject* → LinMap* (Phase 2)
- **stdlib**: Std/datetime immutable calendar library + 3 compiler soundness fixes
- **stdlib**: Weekday literal-union + narrowTo* Int64 narrowing casts
- **checker**: Allow closed int-literal unions as index-signature keys
- **stdlib**: Add parseUInt8/16/32/64, parseInt64, parseFloat32 + tryParse* variants
- **check**: Hoist inner function literals within block scope
- **stdlib**: Std/datetime fixed-offset OffsetDateTime (Tier-1 timezones)
- **check**: Accept integer-literal-keyed object literals against int-literal-union records
- **reset**: Cluster A — migrate tagged_as_object consumers to read maps directly
- **reset**: Cluster B — lin_sumnode_materialize returns LinMap, fix callers
- **reset**: Cluster C — CAP_OBJECT uses LinMap (not LinObject) for release/clone
- **reset**: Cluster D part 1 — remove TAG_OBJECT producers from runtime + dead codegen fields
- **reset**: Cluster D — delete object.rs, remove all TAG_OBJECT infrastructure
- **lang**: Retire the Json type alias — AnyVal is the sole dynamic top type
- **runtime**: Add opt-in mimalloc global allocator behind cargo feature
- **lsp**: Colour function-typed val/var definition names as `function`
- **lsp**: Emit uniform function semantic tokens for dot-method call names
- **ir,codegen**: 0xFE inline sealed-record arrays (Phase 1, escape-gated)
- **ir,codegen**: 0xFE inline sealed-record arrays (Phase 2, container-escape-ok)
- **runtime**: Add LIN_SMI_STATS=1 instrumentation to alloc_tagged
- **runtime**: Add SMI infrastructure behind cargo feature `smi` (default OFF)
- **columnar**: Wire Phase-1 columnar (0xFC) record arrays into codegen
- **frozen**: Freeze repacks 0xFD pointer-backed record arrays to 0xFE inline
- **lsp**: Add Organise Imports source action (SOURCE_ORGANIZE_IMPORTS)
- **check**: Function overloading by parameter types (ADR-074)
- **check**: Cross-module function overloading (ADR-074)
- **check**: Numeric-conversion tie-break for overload resolution (ADR-075)
- **stdlib**: Fold number narrowTo* into to* overloads (ADR-075)
- **lsp,vscode**: Test UX improvements — suite CodeLens, grouped tree, runSuite cmd, result surfacing (A-E)
- **check**: Add TypeScript-style drill-down for type-mismatch diagnostics
- **check**: Name-preserving display for map-keyed type aliases
- **check**: Extend mismatch drill-down to assignment/annotation sites
- **stdlib,ir**: Condition-only while(() => Boolean) loop overload (ADR-081)
- **check**: Type BigInt/Decimal/Regex as opaque handles instead of AnyVal
- **check**: Drive generic inference from the call's expected result type
- **parse,check**: Destructuring lambda parameters (bare + parenthesized)
- **check**: Error on inner-scope variable shadowing
- **check**: Narrow index places after assignment; admit stable place-path keys
- **ir**: Auto-vivify intermediate maps on nested index-assignment
- **stdlib**: Keys() returns the map's native key type K[]
- **check**: Add TypeScript-style utility types (Partial/Pick/Omit/...) + keyof
- **check**: Narrow through compound && / || / ! conditions in if branches
- **parse/check/ir/codegen**: Add spread elements in array literals
- **stdlib**: Add callback-taking std/object.entries overload
- **ir**: Static RC-balance verifier over LinIR (LIN_VERIFY_RC, off by default)
- **ci**: Promote the RC-balance verifier to a strict CI gate

### Other

- Initial spec
- Implement lin-lang interpreter with stdlib and test suite

Complete tree-walking interpreter for the lin language specification:
- Hand-written lexer with indentation tracking (INDENT/DEDENT)
- Pratt parser for expressions, recursive descent for declarations
- Dynamic typing with runtime type tags for is/has checks
- Partial application, dot-chaining, closures with mutable capture
- Pattern matching (is type/literal, has shape, when guards)
- String interpolation, safe bracket access (null propagation)
- Module system with embedded stdlib (io, string, number, array, iter)
- 22 integration tests, 9 example programs all passing
- Fix postfix parsing after DEDENT, expand test suite to 60 tests

Fix a parser bug where `[x]` at block level after an indented function
body was incorrectly parsed as index access. The postfix loop now
suppresses `[` and `(` when the previous token was a DEDENT.

Add 38 new integration tests covering: negative literals, assignment
as expression, non-exhaustive match errors, is/has as boolean exprs,
string escapes, block expressions, dot partial application, boolean
negation, string/numeric comparison, logical operators, if block
branches, IEEE 754 floats, null propagation, comments, mixed numerics,
array pattern matching, object rest destructuring, over-application
errors, modulo, shared mutable closures, recursion, iter builtin, and
nested data access.
- Support continuation lines (&&/||) across newlines in parser

The parser now looks past Newline tokens for && and || operators,
matching the lexer's continuation-line behavior (suppressed INDENT on
lines starting with && or ||). This enables multi-line conditions:

  val x = a >= 18
    && active

Also adds 6 new tests for continuation lines, import aliasing, tuple
dot application, and array rest destructuring (66 total).
- Add data pipeline and custom iterator examples, improve CLI

New examples demonstrate:
- data_pipeline.lin: tagged unions, pattern matching, chaining, safe
  bracket access, closures in a realistic data processing scenario
- custom_iterator.lin: iter() built-in for Fibonacci sequences and
  countdown iterators with closure capture

CLI now supports reading from stdin with `lin -` and shows the
filename in error messages.
- Implement tail call optimization for direct self-recursion

TCO uses a TailResult enum to detect self-recursive calls in tail
position (if/else branches, block final expressions, match arms) and
loops instead of creating new stack frames. sum(100000, 0) now runs
in constant stack space.

Adds 2 TCO tests (68 total).
- Expand string stdlib with contains, startsWith, endsWith, split, join, replace

Add 6 new string intrinsics and their .lin wrappers. Also add Span::line_col
helper for future error message improvements. Test suite now at 72 tests.
- Add push, concat, keys, values, entries intrinsics

Array operations (push mutates, concat creates new) and object
introspection (keys, values, entries) for working with JSON data.
74 tests passing.
- Implement map/filter/reduce in .lin stdlib using for+push

The array stdlib now uses the language's own for loop and push to
implement map, filter, and reduce — demonstrating the "thin runtime,
fat stdlib" principle. The global built-in versions remain as fallbacks
for direct use without imports.
- Implement range and iterOf in .lin using iter built-in

Both now produce proper opaque Iterator values instead of materialized
arrays, matching the spec's design for lazy iteration. The global
built-in range (which materializes) remains as fallback for direct use.
- Fix multi-statement lambda bodies inside parentheses

Lambda bodies like `x => val y = x * 2; y` inside .for() or .map()
now parse correctly. The parser detects val/var tokens as the signal
for a multi-statement body when INDENT/DEDENT are suppressed by
balanced delimiters.

76 tests passing.
- Add forward references, user module imports, and stdlib array functions

- Forward references between top-level functions via mutable cell pre-scan
  (enables mutual recursion without ordering constraints)
- User module loading from filesystem (relative path resolution)
- New stdlib/array functions: find, some, every, flatMap, indexOf, reverse
- Showcase example demonstrating full language capabilities
- Multi-file example demonstrating user module imports
- 82 integration tests (up from 76)
- Fix multi-line import statements

The lexer left at_line_start=true when inside balanced delimiters,
causing spurious INDENT tokens after closing braces. Now at_line_start
is always reset, preventing stale state from triggering indentation
handling after returning to unbalanced context.
- Add line numbers to runtime error messages

Key errors (undefined variable, undefined function, array OOB, cannot
call) now include [line:col] position from the source span, making it
much easier to locate problems in larger programs.
- Add charAt, repeat string functions and __stringRepeat intrinsic
- Document ADR-017: lexer at_line_start reset fix
- Add compiler, vscode extension
- Compiler
- Compiler improvements
- Remove interpreter, implement missing compiler functionality
- Use stdlib in stdlib where possible, remove globals, fix numerous issues, add test functions, add templating
- Add to stdlib
- Build process, compiler options, memory management
- Fix optional chaining
- Add object assignments
- Self-contained VSIX with dot-completion, auto-import, and bundled binaries
- Simplify files glob to dist/* to fix softprops/action-gh-release
- Platform-specific VSIXs with marketplace publishing
- Fix VSIX version stamp (export PATCH env var for node)
- Add hash stdlib
- Initial logo
- More memory management
- Make marketplace publish non-blocking so artifacts always upload
- Memory management
- Add sleep after tag delete to avoid race on re-create
- Add dist listing step to debug release upload
- Replace softprops action with gh CLI for rolling release
- Write release notes to file to avoid YAML quoting issues
- Use --cleanup-tag on gh release delete so tag is also removed
- Remove continue-on-error from marketplace publish to surface real errors
- Fix command titles and add onCommand activation events
- Fix dot-completion returning empty list when receiver type unresolved
- Fix vsce publish -- drop --target when using --packagePath
- Update gitignore and ext lock
- Merge branch 'worktree-agent-ac4f4f64170108994'
- Include node_modules in VSIX -- vscode-languageclient was being excluded
- Update devcontainer
- Bundle node_modules, add icon, bump to 0.3.1, fix --no-dependencies
- Icon for vscode extension
- Update workflow
- Add matrix, dijkstra, and web-server multi-file projects
- Phase 4: cross-block RC elision in LinIR pipeline

Extend the Perceus-style RC elision pass to find Retain/Release pairs
that span multiple basic blocks, using BFS over CFG successors (capped
at BFS_BLOCK_LIMIT=8 blocks to bound compile-time cost).

- Activated the previously-unused liveness analysis (renamed _liveness → liveness)
- Added block_index HashMap for O(1) BlockId → index lookup
- Renamed find_paired_release to find_paired_release_in_block (same-block only)
- Added find_paired_release_cross_block: BFS over successors to find the
  Release when the Retain is at the end of a block
- Added helpers: temp_survives_to_block_end, find_release_at_block_start,
  block_is_clean_for, block_temp_survives, terminator_successors
- 4 new unit tests covering cross-block elision scenarios
- Updated docs/MEMORY_MANAGEMENT.md Phase 4 status to complete
- Merge phase4: cross-block RC elision in LinIR pipeline
- Update TODO
- Phase 2b: fix 5 RC leak gaps in codegen

Gap 1 (var reassignment): release old heap value from alloca before
overwriting in compile_local_set, guarded by a non-null check.

Gap 2 (var scope-exit): track heap-typed Var slots in Block compilation
and release the current alloca value at scope exit, skipping heap_var_slots
(closure-shared cells) and the result slot.

Gap 3 (mixed if/match ownership): when one branch of an if or match
produces an owned alloc and another produces a borrowed reference,
retain the non-owned branch before its unconditional branch to the merge
block so both branches arrive at the PHI with consistent ownership.

Gap 4 (match scrutinee): after the merge phi in compile_match, release
a fresh scrutinee allocation when it is a concrete heap type (skips
union/TypeVar scrutinees handled by the switch path).

Gap 5 (string interp TypeVar temps): mark TypeVar/Union interpolation
parts as is_fresh=true in compile_string_part_owned because
lin_tagged_to_string always returns a freshly allocated LinString*.

All 128 integration tests pass.
- Merge phase2b: complete Phase 2 RC emission gaps in codegen
- Merge fs-api-improvements: redesign std/fs API with Unix-style naming
- Phase 0: capture IR-path parity baseline ledger (121/128 failing)
- Phase 1a: resolve imported-function/val calls in IR lowering

Import bindings were lowered to dead placeholder temps, so every call to an
imported symbol (including print) vanished. Resolve import/foreign-import slots
to CallTarget::Named(<mangled symbol>) and imported non-fn vals to their
zero-arg __val wrappers, boxing concrete args passed to Json/union params.

IR-leg integration: 7 -> 45 passing. AST leg unchanged (128/128).
- Phase 1b: fix top-level function FuncId assignment in IR lowering

Top-level function vals were lowered with a freshly-allocated FuncId instead of
the one pre-assigned in global_fn_slots, so CallTarget::Direct referenced a
non-existent function and panicked. Reuse the pre-assigned id, and allocate
main as FuncId(0) so codegen names it 'main'.

IR-leg integration: 45 -> 51 passing. AST leg unchanged (128/128).
- Phase 1c: ToString dispatch by input type, not LLVM value kind

compile_to_string_value dispatched on the LLVM value kind, so a Str (a pointer)
was treated as a tagged ptr and stringified as garbage (broke string interp).
Thread argument static types into compile_ir_intrinsic and delegate ToString to
the type-driven value_to_string_simple.

IR-leg integration: 51 -> 54 passing. AST leg unchanged (128/128).
- Phase 1d: carry object/key types on IR Index; unbox boxed containers

The Index instruction carried only the result type, so indexing a Json-boxed
object (e.g. stat(path)["size"]) called lin_object_get directly on the
TaggedVal* and returned null. Add obj_ty/key_ty to Index; in compile_ir_index
unbox union/TypeVar containers and boxed keys before the runtime accessors, and
dispatch array-vs-object by object type. Unblocks the fs/http/server cluster.

IR-leg integration: 54 -> 67 passing. AST leg unchanged (128/128).
- Phase 2: lower IndexSet + fix flat-array index reads in IR path

Add an IndexSet IR instruction and compile_ir_index_set (object/array/dynamic
dispatch, mirroring AST compile_index_set). Fix compile_ir_index to read flat
scalar arrays via flat_array_get and Json results via lin_array_get_tagged,
instead of always treating elements as TaggedVal* (which produced garbage for
flat Int32 arrays after assignment).

IR-leg integration: 67 -> 69 passing. AST leg unchanged (128/128).
- Phase 4 (pre): scope if-branch owned temps to their own branch

lower_if registered heap temps allocated inside then/else branches in the
enclosing scope, so the merge block released BOTH branches' temps — but only one
branch executed, freeing undefined values (SIGABRT / misaligned-pointer release).
Give each branch its own ownership scope, releasing branch-local temps before the
jump to merge and keeping the branch result. Surfaces the loop-RC risk class early.

AST leg 128/128; IR leg 69 (no regression; fixes latent heap corruption).
- Phase 2c: carry operand type on IR Binary for eq/cmp dispatch

The Binary instruction stored only the result type, so == and comparisons saw
lty=Bool and did scalar comparison instead of object/array deep equality
({..}=={..} returned false). Add operand_ty to Binary and pass it to
compile_binary_op_values as the operand type.

IR-leg integration: 69 -> 75 passing. AST leg unchanged (128/128).
- Phase 4a: add Phi instruction for SSA merges in IR path

The IR codegen used a flat temp_map with no SSA merge: lower_if copied both
branches into a shared result temp, and the single-pass codegen let the
last-compiled branch's value win for BOTH runtime paths (if-expressions returned
wrong values / crashed). Add a Phi IR instruction recording the actual
predecessor block per branch, lowered to an LLVM phi. This is the value-merge
infrastructure the loop lowering also needs.

IR-leg integration: 75 -> 83 passing. AST leg unchanged (128/128).
- Phase 4b: wrap capture-less functions in closure ABI on MakeClosure

A named/top-level function (no captures) is compiled without an env param, but
closure call sites invoke fn_ptr(env, args...). Storing the raw fn ptr shifted
all args by one (apply(add,7) returned 7 instead of 14). For capture-less
MakeClosure targets, emit an env-ignoring wrapper via wrap_named_fn_as_closure
and also defer phi backpatching so loop back-edges resolve.

IR-leg integration: 83 -> 87 passing. AST leg unchanged (128/128).
- Phase 4c: lower loops to explicit IR blocks (for/while/map/filter/reduce/range)

Option B core: control-flow intrinsics now lower to explicit LinIR basic blocks
(header phi + back-edge + body-closure call) instead of opaque runtime calls.
- Added ArrayAlloc / FlatArrayAlloc / FlatArrayPush intrinsic codegen.
- Callback ABI: box concrete args to Json params, coerce closure returns to the
  declared (boxed) return type, re-box union-operand arithmetic results.
- Fixed compile_ir_box/compile_ir_coerce to HEAP-box (lin_box_*) instead of a
  stack alloca, so boxed values that escape (returned / stored / captured) don't
  dangle — this was the [object] garbage bug.

IR-leg integration: 87 -> 92 passing. AST leg 128/128. Known remaining: a loop-RC
double-free segfault (values correct, exit cleanup corrupts the heap).
- Phase 4d: retain Function-typed args to balance callee consume

AST-compiled stdlib callees release their Function-typed parameters at return.
A closure passed from IR-compiled main was thus freed by the callee and then
released again at module-scope exit -> double-free segfault (surfaced with two
map/filter calls). Retain Function-typed args before Named/Direct calls so the
callee's release is balanced.

IR-leg integration: 92 -> 94 passing. AST leg 128/128.
- Phase 4e: match Phi merge, scrutinee boxing, Direct-call arg boxing, FieldGet obj_ty

- lower_match merged arms with a shared Copy (last arm won for all paths -> [object]);
  now emits a Phi and boxes the scrutinee so is/has tag tests work.
- Box concrete args to Json params for global (Direct) function calls, matching the
  imported-call path (fixes user fns taking Json, e.g. match-based describe).
- Add obj_ty to FieldGet; unbox boxed-object containers before lin_object_get (fixes
  destructuring a boxed Json param, which had regressed).

IR-leg integration: 94 -> 95 passing. AST leg 128/128.
- Phase 4f: literal patterns compare by value; fix Panic double-terminator

- is-literal patterns (is "Dave") were lowered as type-only checks, matching any
  same-typed value. Now emit a value equality: box the literal to Json and compare
  via lin_tagged_eq (declared with its real i8 return + truncate; an i1 decl read
  garbage bits and compared as always-true).
- Panic instruction codegen emitted build_unreachable AND the block's IR terminator
  also emitted one -> 'terminator in middle of block'. Drop it from Panic.

IR-leg integration: 95 -> 97 passing. AST leg 128/128.
- Phase 7: implement TCO TailCall terminator (structural loop transform)

The TailCall terminator was a build_unreachable stub, so deep self-recursion
stack-overflowed. Functions containing a TailCall now get a param-alloca prologue
(tco_entry) that stores incoming params and branches to the first IR block, which
becomes a loop header reloading params each iteration. TailCall stores the new arg
values into the param allocas and branches back. Post-tail-call continuation blocks
are marked 'diverged' so they are not treated as live phi predecessors.

count(1_000_000, 0) now returns 1000000 with no overflow.
IR-leg integration: 97 -> 98 passing. AST leg 128/128.
- Phase 6: partial application in IR Call handler

Under-applied Direct/Named calls (fewer args than arity, Function result type) now
build a partial-application closure via build_partial_application_values (a
value-input port of the AST build_partial_application). add(5)(10) -> 15.

IR-leg integration: 98 -> 100 passing. AST leg 128/128.
- Phase 6b: unbox narrowed Json slots on LocalGet

A Json parameter narrowed to a concrete type inside a match arm (is String => x)
read the boxed TaggedVal* without unboxing, yielding null/garbage. LocalGet now
emits a Coerce when the slot's stored type is union/Json but the use site wants a
concrete type.

IR-leg integration: 100 -> 101 passing. AST leg 128/128.
- Phase 6c: closure env captures (EnvCapture) + uniform boxed closure return ABI

Closures capturing values crashed two ways: (1) env reads were lowered as
lin_object_get on the raw env struct (wrong) -> added an EnvCapture IR instruction
that loads from byte offset 8+index*8, matching make_closure_struct; (2) a closure
returning a concrete scalar was invoked through the opaque-Function ABI which
expects a ptr return -> closures now use a uniform Json (boxed) return so any
Function value is callable without knowing its concrete return type.

Capturing-param closures (adder(10)(5)->15) work. Mutable var-capture-by-ref still
pending. IR-leg 101 passing. AST leg 128/128.
- Phase 5 (partial): IR codegen for async/await/exit intrinsics

Add Async/Await/Exit Intrinsic variants + lowering mappings + value-input codegen
(call_thunk_value runs a thunk closure via the uniform boxed ABI, wraps in a
promise; await unwraps). Note: stdlib async/await wrappers are AST-compiled today,
so these fire only once the IR path compiles imports too. No regression (101).
AST leg 128/128.
- Phase 4g: box concrete values in is/has and union-typed slots

- is/has expressions now box a concrete operand before the tag/shape check.
- Val/Var binding a concrete value to a Json/union slot coerces (boxes) it, so later
  reads see a TaggedVal* (e.g. val x: Json = 42; x is Int32).
- compile_ir_has_pattern unboxes the boxed object + guards the object tag.
IR-leg 102 passing. AST leg 128/128.
- Phase 4h: widen mixed int/float operands in IR binary ops

5 + 3.0 panicked (int_add on a float operand). compile_binary_op_values now
widens an int operand to f64 when the other side is float, for arithmetic and
comparison. IR-leg 102 -> 103 passing. AST leg 128/128.
- Phase 3/4: coerce array-literal elements to the element representation

MakeArray lowering now coerces each element to the array's elem_ty, so a
heterogeneous (Json) array boxes its concrete elements before pushing. Fixes
object toString and homogeneous arrays; a boxing edge for booleans inside
heterogeneous literal arrays remains. No regression (103 passing). AST leg 128/128.
- Phase 6d: complete uniform closure return ABI (indirect calls + boxed named-fn wrapper)

Closures return boxed Json, but indirect call sites built the call signature from the
expected concrete return type and named-fn wrappers forwarded a concrete return -> the
boxed ptr was read as a scalar (or vice versa), garbage/crash for curried and
higher-order calls. Now: indirect closure calls always use a ptr return and unbox to
the expected type; capture-less MakeClosure uses wrap_named_fn_as_closure_boxed which
boxes the wrapped fn's return. higher_order_functions, curried closures work.

IR-leg 103 -> 107 passing. AST leg 128/128.
- Phase 3b: array rest destructuring via lin_array_slice_tagged; auto-declare Named runtime calls

...rest now slices arr[elements.len()..length] via lin_array_slice_tagged instead of
copying the whole array. The IR Named-call path auto-declares unknown runtime symbols
from the arg/return types so such calls link.

IR-leg 107 -> 108 passing. AST leg 128/128.
- Phase 4i: array pattern matching (is [], is [a,b], is [x,...rest])

Array patterns were lowered as a type-only check against Type::Never (never matched).
Add an ArrayLenCheck IR instruction (value is-array AND length ==/>= n) and lower
Is(Array{..}) to it; element bindings reuse the Index path (which unboxes the boxed
scrutinee). IR-leg 108 -> 109 passing. AST leg 128/128.
- Phase 4j: has-array patterns + array-pattern rest binding

Has(Array) patterns use ArrayLenCheck like Is(Array); array-pattern rest binding
slices the remaining elements via lin_array_slice_tagged (unboxing the boxed
scrutinee first). has [first, ...rest] works. IR-leg 109 -> 110 passing.
- Phase 4k: object rest destructuring (ObjectRest instruction)

val { a, ...rest } = obj now binds rest to a new boxed object with all fields except
the destructured ones, via lin_object_copy_except. IR-leg 110 -> 111 passing.
- Phase 4l + 6e: lower iter() to IR blocks; partial-app wrapper returns boxed

- lower_iter: iter(init,cond,next,current) builds a Json array via an explicit loop
  (state phi carried as Json; the four callbacks invoked through the uniform closure ABI).
- build_partial_application_values now returns a boxed TaggedVal* and boxes the underlying
  call result, matching the uniform closure return ABI (a regression from making indirect
  calls expect ptr returns). Fixes iter_builtin, iterator_restart, and partial application.

IR-leg 111 -> 113 passing. AST leg 128/128.
- Phase 4m: coerce if-branch values to result type; has-pattern value constraints

- lower_if coerces each branch result to the if's result representation (e.g. an Object
  branch boxed to a Json if-result), so the phi inputs agree and a function returning
  Json from an if actually returns a boxed value.
- has { "k": lit, binding } patterns now check the field value equals the literal (AND-ed
  with field presence), not just presence.
Both regression-free. A separate RC-ordering bug (object string keys freed when a
returning function's scope exits) still affects match-on-returned-object. IR-leg 113. AST 128/128.
- Phase 4n: keep pre-coercion temp when boxing a function return

A function returning Json from a concrete body (e.g. an object) boxed the result but
the scope-release then freed the original object the box wraps -> dangling object on
return (crash matching a returned object). pop_scope_releasing_keep retains both the
boxed return and the raw pre-coercion temp.

IR-leg 113 -> 114 passing. AST leg 128/128.
- Phase 4o: mutable var captured by closure via heap cells (ADR-015)

A var mutably captured by an inner closure now lowers to a heap cell (MakeCell):
the slot holds the cell pointer, reads/writes go through CellGet/CellSet, and the
closure captures the cell pointer (EnvCapture loads it; the inner slot is marked a
cell). Pre-scan collects mutably-captured var slots. Counter closures (makeCounter)
now correctly share and mutate state. IR-leg 114 -> 115 passing. AST leg 128/128.
- Phase 4p: bind before guard; guard has-pattern on non-objects

- lower_match: emit pattern bindings BEFORE the guard, since guards reference them
  (has { name, age } when age > 30).
- compile_ir_has_pattern: branch on the object tag so lin_object_has is only called on
  actual objects (a string/other scrutinee no longer derefs a non-LinObject pointer).
pattern_matching_has works. IR-leg 115 -> 116 passing. AST leg 128/128.
- Phase 4q: coerce call args to param numeric width; equalize int widths in binops

- lower_coerce_arg: widen/narrow a concrete numeric arg to the callee's param type
  (e.g. Int32 literal 0 -> Int64 param), in addition to union boxing.
- compile_binary_op_values: sign-extend the narrower operand when integer widths differ
  (Int64 n vs Int32 literal 0 in n == 0), so ICmp/arith operands agree.
Unlocks Int64 TCO. IR-leg 116 -> 118 passing. AST leg 128/128.
- Phase 4r: fix bool/scalar + null boxing into tagged arrays

- tagged_array_push_value: zero-extend small scalars (bool/i8/i16/i32) to i64 before
  storing in the push cell, since lin_array_push copies a full 8 bytes ([true,false]
  no longer reads garbage -> [true,true]).
- lin_array_push_tagged: a null TaggedVal* is the Json null value -> store a TAG_NULL
  entry instead of dereferencing null (heterogeneous arrays with null no longer crash).
IR-leg 118 -> 119 passing. AST leg 128/128.
- Phase 4s: null-safe lin_unbox_ptr for chained index null propagation

obj[missing][key] crashed: indexing the resulting null container unboxed a null
TaggedVal*. lin_unbox_ptr now returns null for a null input, so safe bracket access
propagates null (spec 6.1) instead of dereferencing. speculative_reads works.
IR-leg 119 -> 120 passing. AST leg 128/128.
- Phase 4t: keep raw pre-coercion temp in if-branches (boxed-object RC)

lower_if's per-branch scope released the raw object that the kept boxed result wraps
(same class as the function-return fix). Use pop_scope_releasing_keep([val, raw]).
Single-block match-on-returned-object now correct; a multi-match compiler-side crash
remains. AST leg 128/128.
- Phase 4u: branchless has/arraylen-check; per-arm ownership scopes

- compile_ir_has_pattern / ArrayLenCheck now use branchless runtime helpers
  (lin_value_has_field, lin_value_array_len_check) instead of emitting internal LLVM
  branches — keeps each as a single basic block, avoiding out-of-order block creation
  that broke SSA dominance when used in match arms.
- lower_match: each arm body runs in its own ownership scope (keeping the result),
  so an arm's heap temps are released within the arm, not at enclosing-scope exit where
  only one arm ran. Also track per-IR-block exit LLVM block for phi predecessors.
- Multi-match programs (two match blocks) now compile/run; a remaining dominance issue
  affects match-on-if-returning-objects (tagged_unions). IR-leg 120 (stable). AST 128/128.
- Phase 4v: scope has-pattern value-constraint temps to the test block

The transient comparison temps (boxed literal, fetched field) in a has value-constraint
were registered owned in the enclosing scope and released at module exit — but they are
defined in a per-arm test block that doesn't dominate the exit (SSA violation). Scope
them so they release in the test block. tagged_unions works. IR-leg 120 -> 121. AST 128/128.
- Phase 4w: box == rhs by its value kind, not the (Bool) result type

x == 3 with x:Json boxed the literal 3 as a Bool (using result_ty), so lin_tagged_eq
saw mismatched tags and returned false. Box the rhs by its actual LLVM value kind via
llvm_value_concrete_type. Fixes stdlib some/every. IR-leg 121 -> 122. AST 128/128.
- Phase 4x: recognize any-width int key as array index

lines[0] with an Int32 literal index was treated as object access (key check only
accepted i64), passing an i32 to lin_object_get -> signature mismatch. Use key_ty
numeric / non-bool-int to detect array indexing. Fixes fs_read_lines.
IR-leg 122 -> 123. AST 128/128.
- Phase 4y: closures stored in arrays (unbox boxed callee + retain element)

- Indirect call: unbox a Json-typed callee (e.g. retrieved from arr[0]) to the closure
  struct before dispatch.
- MakeArray: retain Function-typed elements so the array's ownership is balanced against
  the element's scope-exit release (a closure stored in an array that outlives the
  constructing function no longer dangles).
Fixes closure-in-array and multiple_closures_share_var. IR-leg 123 -> 124. AST 128/128.
- Phase 5b: module-level vals as globals for closure access

A closure referencing a top-level val read a placeholder (the val lives in main's SSA
temps, invisible to closures). Top-level non-function vals are now published to per-slot
LLVM globals (GlobalValSet in main); closures load them via GlobalValGet. Fixes
async_val_capture and any closure over a module val. IR-leg 124 -> 125. AST 128/128.
- Phase 5c: register foreign-library link paths on the IR path

FFI calls failed at link time (undefined reference) because foreign_lib_paths is
populated by the AST compile_stmt, which the IR path skips. Collect ForeignImport
lib paths from the typed module in the IR branch of compile(). FFI works.
IR-leg 125 -> 126. AST 128/128.
- Phase 5d: void closures return void (not boxed Json)

A closure/function with a Null/Never return was forced to the boxed-Json ABI, emitting
Return(Some(value)) into a void LLVM signature (verifier error). Keep void returns void:
effective_ret stays Null/Never and the terminator is Return(None). Fixes async.test and
worker_request_reply. IR-leg 126 -> 127. AST 128/128.
- Phase 5e: tagged comparison ops + forced concrete return for callback args

- compile_binary_op_values: boxed (union) <,<=,>,>= operands use lin_tagged_cmp (handles
  strings and numbers), fixing string sort/comparison through Json.
- A closure passed as a callback argument whose parameter declares a concrete (non-union,
  non-void) return type is now compiled to return that concrete type (lower_call_arg ->
  lower_callback_arg), so AST-compiled higher-order callees receive a raw value.
- Also: box == rhs by its value kind (earlier), unbox boxed indirect callee.
No regression (127/128 integration). AST 128/128. groupBy/countBy with computed keys
still hit an AST-stdlib closure-ABI corner (stdlib-suite only).
- Phase 5f: only force concrete callback return when callback params are concrete

A callback with union/Json (TypeVar) params is called by AST stdlib via the
boxed-return convention (build_closure_call_typed boxes args + unboxes the ptr result),
so such closures must keep the uniform boxed ABI. Restrict the forced concrete return to
callbacks whose params are all concrete. Keeps string sort working; safe ABI match.
127/128 integration, 10/14 stdlib. AST 128/128.
- Phase 5g: capture-less anonymous closures use the uniform boxed return ABI

The uniform-boxed return was keyed on is_closure (has captures), so a capture-less
anonymous closure (e.g. groupBy's x => "all") returned its raw declared type. But it is
still invoked via the closure calling convention — including AST build_closure_call_typed,
which reads the result's payload at offset 8 — so a raw String made AST read the string's
data bytes as a pointer (crash 0x6c6c61 = "all"). Key the boxed ABI on 'anonymous'
(no pre-assigned FuncId) instead, covering capture-less closures. groupBy/countBy with
computed keys now work. No integration regression (127/128).
- **lin-ir**: IR-compile imported modules — partial (integration 128/128, stdlib 5/14)
- **lin-ir**: IR-compile imports — 128/128 integration, 11/14 stdlib
- Merge ir-imports: compile imported modules through the LinIR pipeline

Imports (the entire stdlib) now compile via lower_import_module + compile_import_from_ir
instead of the AST register_import path, removing the IR path's dependency on the legacy
AST compiler for imports. This unblocks Phase 10 (legacy deletion).

Parity: 128/128 integration and 14/14 stdlib on both legs; all stdlib ASan-clean on the
IR leg. ~15 RC/ABI/codegen fixes (cross-module FuncId prefixing, Is(Object) pattern field
checks, resolve_lin_str u64 discriminator, runtime key-tag Index dispatch, container
element ownership transfer, match-scrutinee transfer, full async family, etc.).
- Phase 9: flip default compilation path to LinIR

The LinIR pipeline is now the default for both the main module and imports. The legacy
TypedAST path remains behind a LIN_USE_AST=1 escape hatch (one-release deprecation window)
and is still used for coverage instrumentation (AST-only). CI matrix axis renamed to
backend: [ir, ast]; both legs green (128/128 integration, 14/14 stdlib each).
- Phase 10: delete the legacy TypedAST compilation path (Milestone 2)

LinIR is now the sole compilation backend. Removed the AST-direct codegen entirely:
compile_module/register_import/register_import_with_source/set_source and the ~60-function
private cascade (compile_expr, compile_call family, compile_intrinsic_call,
compile_async_intrinsic, compile_match family, try_tco_tail_call, the TypedExpr loop forms,
build_partial_application, compile_make_array/object, compile_if/index/index_set, value_to_string,
compile_function_body, ...), plus AST-only state (FnCtx, SlotStorage, TcoState, and the dead
Codegen runtime-fn/slot fields).

codegen.rs: 7,685 -> 3,322 lines (~5,900 removed). Removed the LIN_USE_AST escape hatch and
the CI backend matrix axis.

lin test --coverage is stubbed (errors 'temporarily unavailable') since its instrumentation
lived only in the AST path; CoverageEmitter scaffolding retained for a future IR port.

Gate: cargo test --workspace green (128/128 integration + all unit), stdlib 14/14, examples
run, stdlib ASan-clean. Docs (CLAUDE.md, ledger) updated to describe the single IR pipeline.
- Merge branch 'master' into lowlevel-bitwise
- **lin-ir**: IR-compile imported modules — partial (integration 128/128, stdlib 5/14)
- **lin-ir**: IR-compile imports — 128/128 integration, 11/14 stdlib
- Phase 9: flip default compilation path to LinIR

The LinIR pipeline is now the default for both the main module and imports. The legacy
TypedAST path remains behind a LIN_USE_AST=1 escape hatch (one-release deprecation window)
and is still used for coverage instrumentation (AST-only). CI matrix axis renamed to
backend: [ir, ast]; both legs green (128/128 integration, 14/14 stdlib each).
- Phase 10: delete the legacy TypedAST compilation path (Milestone 2)

LinIR is now the sole compilation backend. Removed the AST-direct codegen entirely:
compile_module/register_import/register_import_with_source/set_source and the ~60-function
private cascade (compile_expr, compile_call family, compile_intrinsic_call,
compile_async_intrinsic, compile_match family, try_tco_tail_call, the TypedExpr loop forms,
build_partial_application, compile_make_array/object, compile_if/index/index_set, value_to_string,
compile_function_body, ...), plus AST-only state (FnCtx, SlotStorage, TcoState, and the dead
Codegen runtime-fn/slot fields).

codegen.rs: 7,685 -> 3,322 lines (~5,900 removed). Removed the LIN_USE_AST escape hatch and
the CI backend matrix axis.

lin test --coverage is stubbed (errors 'temporarily unavailable') since its instrumentation
lived only in the AST path; CoverageEmitter scaffolding retained for a future IR port.

Gate: cargo test --workspace green (128/128 integration + all unit), stdlib 14/14, examples
run, stdlib ASan-clean. Docs (CLAUDE.md, ledger) updated to describe the single IR pipeline.
- Fix RC leak: release Function-typed params at callee exit

Every caller retains Function-typed arguments via retain_call_arg before passing
them (mirroring the callee's responsibility to release). When a Function param
was never read inside the body (no LocalGet, so never registered in the body
scope), the callee exited without releasing it, permanently leaking the rc
contributed by the caller.

Fix: push a dedicated param scope frame before the body scope in
lower_function_expr_with_id. Register each Function-typed explicit param in the
param scope. After the body scope is popped, pop the param scope — releasing any
Function param not being returned to the caller. The keep list is the same as the
body scope pop, so a Function param that IS the return value transfers ownership
to the caller unchanged.

Str/Array/Object params are not registered in the param scope because call sites
do not add an extra unregistered retain for those types; their RC lifecycle is
fully managed by the caller's scope.

All 128 tests pass.
- Merge master into param-release, resolve lower.rs conflict
- Fix RC leak: release Function-typed params at callee exit
- Merge branch 'master' into lowlevel-bitwise
- Merge master (bitwise ops, RC-leak fixes) into closure-abi-unbox
- Merge closure-abi-unbox: cache small-int/bool boxes — LinIR now faster than legacy AST

Eliminates the per-element TaggedVal heap alloc in map/filter/reduce callbacks by interning
small ints [-16,256) and bools as immutable static boxes. The LinIR path, which was ~10%
slower than the deleted TypedAST path, is now ~21% faster (release -O2; mallocs 11.5M->7.1M).
Memory-safe (lin_tagged_release skips cached boxes; ASan-clean) with unit tests for the
cache contract.
- Merge coverage-linir: multi-region line/branch coverage for lin test --coverage

Re-adds lin test --coverage on the sole LinIR backend (the legacy TypedAST
coverage path was deleted in Phase 10), now with line/region granularity
instead of the old function-level counters.

- ir: BasicBlock.span, populated for function-body/if/match/guard blocks
- coverage: CoverageEmitter generalized to N counters + multi-region covmap
- codegen: per-block counter increments, current_source threading, finalize once
- compile: main + non-stdlib import sources threaded; stdlib excluded
- cli test: --coverage rejection removed; instrumented binary kept for report
- Merge master into perf-elem-alloc
- Merge branch 'master' into lowlevel-bytes
- Fix RC leak: release old value on concrete-rc var/global reassignment
- Merge branch 'master' into lowlevel-bytes
- **lin-runtime**: Pin TaggedVal/LinArrayElem layout + guard refcount underflow
- Update todos
- Merge branch 'master' into review-hardening
- Merge branch 'review-hardening'
- Merge branch 'warning-cleanup'
- Add end-to-end benchmark harness for compiled Lin
- Force fresh lin-runtime rebuild to avoid stale-archive skew
- Merge branch 'master' into codegen-split
- Merge branch 'codegen-split'
- Std/bytes + UInt8[] fs migration + flat-array free-layout fix
- Merge branch 'master' into lowlevel-bytes-stdlib
- Merge branch 'master' into worktree-agent-a6631e4a641df79b1

# Conflicts:
#	crates/lin-codegen/src/codegen.rs
- Merge nounwind codegen attrs + benchmark harness

- perf(codegen): mark user/closure functions nounwind (value-based errors
  never unwind; runtime lin_* decls left unmarked since runtime is panic=unwind)
- bench: end-to-end benchmark harness for compiled Lin + stale-runtime guard

Full gate passed: cargo build --workspace, cargo test --workspace (200),
stdlib suite (15/15), all CI examples.
- Merge branch 'master' into lowlevel-bytes-stdlib
- Merge branch 'master' into phase5-split

# Conflicts:
#	crates/lin-check/src/checker.rs
- Merge branch 'master' into phase5-split
- Merge branch 'phase5-split'
- Merge branch 'master' into json-cell-bugfix

# Conflicts:
#	crates/lin-codegen/src/codegen.rs
- Merge branch 'master' into json-cell-bugfix

# Conflicts:
#	crates/lin/tests/integration.rs
- Fix Json var-cell/global use-after-free + reassignment leak (symmetric owning RC model)
- Devcontainer memory
- Merge string-literal interning (immortal cache)

Intern compile-time string literals so each is allocated once instead of
per-evaluation. object_access -9%, no regressions. Full gate + ASan passed.
- Merge branch 'fix-flaky-tests': fix flaky HTTP test under parallel runs
- Merge branch 'master' into uint-display
- Merge branch 'master' into for-callback-leak
- Fix lin_for callback-return per-iteration leak

Anonymous closures use the uniform boxed return ABI; lin_for discarded the
returned TaggedVal* every iteration. Force a union ret_ty so codegen emits a
call ptr, then tag-aware release the box per iteration. Make the module-global
store path symmetric with the captured-cell path (clone-on-store) so the
released return is never an alias of the global's value.

Halves the per-iteration leak for callback-return-dominated bodies (~64->32
B/iter). Sibling per-iteration leaks (toString string temps, print-arg boxes,
tagged-array element boxes) remain and are tracked separately.
- Merge branch 'fold-orphan-tests': consolidate stdlib test coverage
- Merge branch 'master' into flat-unsigned-display
- Default argument values: parser + type checker (front-end)

Trailing-comma inversion for currying; Type::Function.required;
default-fill vs partial in infer_call/infer_dot_call; optional-last rule.
Backend (IR adapters + closure descriptor) not yet implemented.
- Default argument values: IR adapters + closure descriptor (backend)

- IR: synthesize per-arity default-fill adapters (f$default{k}) in the
  defining module; route static direct/dot/imported calls to them.
- Codegen: closure struct grows 32->40 bytes with a default-argument
  descriptor at offset 32; indirect under-arity calls through a function
  value dispatch via the descriptor. Runtime frees 40 bytes.
- Fix pre-existing boxed-ABI-wrapper bug: a function value returning a raw
  String/Array/Object crashed the indirect caller (which unboxes); the
  wrapper now boxes per the real Lin return type.
- Tests: 8 default-arg integration tests (basic, chained, object, indirect
  value, cross-module, trailing-comma currying, too-few error, optional-last
  error); examples/default_args.lin.
- Docs: SPEC 9.5/10.2/10.6, ADR-041.
- Merge feat/default-args: default argument values

Trailing-comma inversion for currying; per-arity default-fill adapters
(static + cross-module); closure descriptor for indirect default-fill.
Fixes a pre-existing boxed-ABI-wrapper bug for function values returning
raw String/Array/Object. See ADR-041 and SPEC 9.5/10.2/10.6.
- Merge branch 'master' into lowlevel-net
- Merge branch 'master' into for-element-box-leak
- Fix for/while per-iteration element-box leak

lower_for/lower_while handed each element to the callback as a fresh
TaggedVal* box (from lin_array_get_tagged or box_to_json) that was never
reclaimed — leaking the 16-byte shell every iteration (~36 B/iter). After the
callback call, reclaim the element box shell via FreeBoxShellIfDistinct (for)
/ FreeBoxShell (while). The _if_distinct guard skips the free when the callback
returned that very box (identity bodies, acc=f(acc,x)), which the loop's
return-box release already reclaimed. Scoped to for/while only — map/filter/
reduce keep the plain path so element-into-result moves are intact.

Flat for over 2M elements: 67MB -> 10.9MB peak. 183/183 integration, 18/18
stdlib. Remaining: nested inner-closure leak + toString/print box temporaries.
- Merge branch 'master' into lowlevel-layer4
- Fix call-argument boxing leak (concrete heap arg → Json param)

When a concrete heap value (Array/Object/Str) is passed to a Json/union
parameter, the lowerer boxes it into a fresh TaggedVal* shell that was never
freed — leaking one box per call (most visible in nested loops:
range(N).for(j => xs.for(...))). Json params are BORROWED (verified: callees
only register Function-typed params for release at exit), so the caller owns
the shell. After the call, free just the 16-byte shell via
FreeBoxShellIfDistinct (guarded against pass-through callees returning the
box). Inner payload untouched — released by the arg's own scope-exit.

Nested-loop probe: 73MB -> 11MB at 2M iters. 186/186 integration, 18/18 stdlib.
Residual ~3.6 B/iter is the separate inner-closure-allocation leak.
- Async design
- Merge branch 'master' into fix-array-closure-rc
- Merge branch 'master' into localset-box-leak
- Merge branch 'master' into compiler-bugfixes
- Merge branch 'master' into localset-box-leak

# Conflicts:
#	crates/lin/tests/integration.rs
- Fix LocalSet box-shell leak + structural deep array equality

Two fixes:
1. LocalSet store into a Json/union cell/global boxed a fresh concrete value
   then cloned it (for the slot + the result) without freeing the transient
   TaggedVal* shell — leaking ~36 B/iter for loops like `last = toString(i)`.
   Now frees the shell via FreeBoxShell after both clones (mirrors Var-init's
   coerce_and_own_store).
2. lin_array_eq compared heap/array elements by POINTER, so arrays of
   distinct-but-equal heap elements compared unequal. Now reads each element
   into a TaggedVal (handling tagged AND flat scalar arrays) and compares via
   lin_tagged_eq — deep structural equality. Fixes the previously-ignored
   test_array_equality_with_heap_elements; the flat-array handling also fixes
   nested arrays like [[1],[2,3]] reached by recursion.

192/192 integration, 18/18 stdlib.
- Merge branch 'master' into fix-array-closure-rc
- Merge branch 'master' into fix-concat-flat
- Merge branch 'master' into fix-array-closure-rc
- Merge fix-array-closure-rc: indirect-call arg boxing + Assertion[] test bodies

- fix: box arguments to Json params in indirect (closure-value) calls (ADR-042)
- test: require Assertion[] test bodies so every assertion runs; migrate all
  stdlib and example test files to the array form
- Raspberry-controller — deathbot RC-car client ported to Lin (Milestone 21 capstone)
- Merge branch 'master' into example-controller

# Conflicts:
#	docs/TODO.md
- **raspberry-controller**: Drop workarounds now that bugs are fixed
- Merge branch 'master' into example-controller

# Conflicts:
#	stdlib/number.test.lin
- Merge branch 'ci-wire-examples'
- Merge branch 'master' into simplify-test-bodies
- Merge simplify-test-bodies: bare assertion arrays + idiomatic dot-syntax

- feat(parse): line-leading [ / ( starts a new statement in inline bodies (ADR-043)
- test: drop 'val checks' wrapper, use bare assertion arrays, convert to
  first-argument dot-syntax across all stdlib and example test files
- docs: update std/test examples in STDLIB.md
- Merge branch 'master' into async-impl

# Conflicts:
#	crates/lin-runtime/src/array.rs
#	docs/DECISIONS.md
- Merge branch 'master' into async-impl
- Merge branch 'master' into async-impl
- Implement deathbot server modules in Lin (protocol, motor, NAL, RTP)
- Merge branch 'master' into deathbot-impl
- **deathbot**: Protocol parses to Float64 (de-workaround after float-widen fix)
- Track owned boxed-union call results for scope-exit release (json-call-result leak)
- Merge branch 'master' into json-call-result-leak
- Fix discarded Json call-result leak (register owned boxed-union results)

register_owned gated on is_rc_type, which excluded union/Json — so an owned
TaggedVal* returned by any Json-returning call (stdlib map/filter/reduce/
concat/keys/sort/...) was never scope-released when discarded or scope-bound,
leaking the box + contents (e.g. discarded map/filter in a loop grew RSS
unbounded). Now register_owned uses needs_owning (incl. unions), with
op-aware transfer_into_container (Push/object_set retain inner; tagged
array_set raw-copies = consume), FreeBoxShell for orphaned shells on raw-copy
pushes, and pop_scope dedup keeping exactly one owned ref per kept temp
(also fixes a pre-existing concrete-rc return-retain leak). Indirect-call and
if/match-phi merges deliberately stay is_rc_type-only (a branch/closure may
yield a borrowed union box; registering would double-free).

filter-in-loop leak fully eliminated (320MB->11MB@2M, flat across N).
map still scales ~31 B/iter from a SEPARATE pre-existing leak: stdlib map's
`var i` counter is a captured heap cell, and captured cells are never freed —
tracked separately. 200/200 integration, 18/18 stdlib, borrowed-return
canaries (minBy/maxBy) clean.
- Merge branch 'master' into deathbot-impl
- Merge branch 'master' into async-impl
- Remove now-dead call_thunk_value
- Merge async-impl: real OS-thread concurrency (ASYNC_DESIGN Phases 0-8)

Turns the synchronous async stub into real concurrency (spec §32):
- Phase 0-1: fault isolation — thunk faults unwind to the thread boundary and
  become Error values at await; nounwind dropped + uwtable under async (ADR-043).
- Phase 2: real async/await on std::thread; LinPromise (mutex+condvar);
  transfer-by-deep-copy (Option C) of thunk envs + results.
- Phase 3: order-preserving parallel; real race/timeout/retry.
- Phase 4: bounded ThreadPool (n workers + MPMC queue) via poolAsync.
- Phase 5: long-lived Worker (thread + mailbox): request/message/close + onShutdown.
- Phase 6: Shared<T> — atomic-RC box + RwLock (ADR-044).
- Phase 7: Frozen<T> — immortal deep-freeze, lock-free concurrent reads (ADR-045).
- Phase 8: TSan CI leg, stress tests, docs.

Also fixes a pre-existing lin_array_eq heap-overflow on flat scalar arrays.

Verified: full gate + ASan green; TSan green on the runtime race tests.
Known deferred (documented): Shared/Frozen compile-time type enforcement,
pool.async exact spelling (shipped as poolAsync), pool.serve, await
nested-promise flatten (§32.2.3), and T|Error / 'is Error' typing (§32.2.2).
- **concurrency**: Tour of all async/threading primitives + tests
- Merge async-gaps: close async spec gaps (§32.2.2 Error, §32.2.3 flatten)

- await auto-flattens nested promises (§32.2.3).
- Built-in Error type { type, message } + structural 'is Error' matching (§32.2.2);
  is <ObjectShape> now field-presence-checks instead of bare object-tag match.
- Removed dead call_thunk_value.

Deferred (ADR-046): Promise<T | Error> parametric typing so the checker rejects an
uninspected Error used as plain T — needs generic Promise<T>, its own project.

231 integration tests pass; ASan green. (The 2 RED examples — data-pipeline,
full-example — are a pre-existing master double-free from the json-call-result-leak
WIP, unrelated to async.)
- Merge fix-asan-ci: build host liblin_runtime.a so lin build's internal link succeeds in ASan leg
- Merge branch 'master' into async-example
- Merge async-example: concurrency tour example + tests

examples/concurrency/ — a small multi-file project illustrating every async/
threading primitive (async/await, parallel, race, timeout, retry, fault
isolation, nested flatten, ThreadPool, Worker, Shared<T>, Frozen<T>), with
tasks.test.lin + services.test.lin asserting every exported helper.

Verified: main.lin runs interpreted + as a native binary; 2 test files pass
(33 stdlib+example test files green total); both test programs ASan-clean.
- Merge test+docs hardening: process-unique fs temp paths + literal-cache comment
- Merge branch 'master' into fix-escaping-arg-box-uaf

# Conflicts:
#	crates/lin-ir/src/lower.rs
- **calc**: Expression interpreter (lexer + parser + evaluator) + tests
- Add concurrency benchmarks (async/await, parallel, pool, lock, worker)
- Merge async-bench: concurrency benchmarks

Adds 5 end-to-end benchmarks for the threading runtime (async/await round-trip,
parallel speedup, ThreadPool dispatch, Shared<T> lock contention, Worker
round-trip), picked up by benchmarks/run.sh, with README guidance on reading
latency-vs-throughput results. Benchmark .lin programs only — no compiler
changes.
- Merge branch 'master' into captured-cell-free
- Merge branch 'master' into captured-cell-free
- Merge branch 'master' into captured-cell-free

# Conflicts:
#	crates/lin-ir/src/lower.rs
- Free provably-non-escaping captured var cells at scope exit

A var mutably captured by a closure becomes a heap cell (MakeCell) that was
never freed — leaking the cell + its owned value on every creation. Most
visible in stdlib map's `var i` counter: a discarded map in a loop grew RSS
unbounded (~31 B/iter).

Adds a conservative escape analysis: a cell is freed (FreeCell) at the
creating function's scope exit ONLY if (1) created in the entry block (SSA
dominance) and (2) every capturing closure was lowered as a synchronous,
non-retained callback argument to a known std/array combinator (for/while/
map/filter/reduce/find/some/every). Any other use (returned, stored, bound,
async, indirect callee) marks the cell escaping → never freed (leak, but
sound — no use-after-free). FreeCell releases the cell's owned value before
freeing the allocation.

map-in-loop leak fixed (73MB->11MB @2M, flat across N). Escape safety verified
(returned mutating counter prints 1,2,3; stored escaping closure matches
master). 241/241 integration, 18/18 stdlib.
- Merge branch 'master' into fix-fnbody-dotchain
- Merge branch 'master' into rationalise-tests
- **report**: CSV->validated report generator + tests
- Merge perf(object): faster object-literal construction (~10% on object_access)
- Merge branch 'master' into rationalise-tests
- Add prefix logical-not operator !
- Merge branch 'master' into fix-eq-boxed-operand
- Merge branch 'master' into rationalise-tests
- **config**: JSON config loader with schema + defaults + tests
- Merge branch 'master' into rationalise-tests
- **codec**: Binary TLV protocol codec + bit twiddling + tests
- **ffi, processes**: FFI demo + subprocess pipeline projects
- **matrix, web-server, dijkstra**: Idiomatic dot-syntax + e2e tests; absorb template
- Merge branch 'master' into shared-type-enforce
- Merge shared-type-enforce: Shared<T> accessor-only compile-time enforcement

Adds Type::Shared(Box<Type>) and wires it through checker/IR/codegen so the only
operations on a Shared value are shared/get/set/withLock — any other op (push,
indexing, …) is a compile-time type error. Shared<T> is invariant and never
widens to Json, so the guard can't be lost. Runtime representation unchanged
(boxed TaggedVal*(TAG_SHARED)). ADR-044 follow-up #1.

Visible under lin build/lin run (which resolve imports). Full gate + ASan green;
new negative test (push(s,7) rejected) + positive (get's copy-out usable).
- Merge branch 'master' into rationalise-tests
- Add ffi/processes mains, dijkstra e2e + web-server template tests, gitignore
- Delete loose feature-demo files; docs point at projects
- Merge stdlib-derust: use index-assign/.for sugar instead of Rust FFI
- Merge branch 'master' into rationalise-tests
- Merge fromjson-and-json-cast: fromJson type-directed JSON decode + close Json->concrete cast hole (ADR-048/049)
- Merge branch 'master' into rationalise-tests
- Merge fromjson-and-json-cast: fromJson type-directed JSON decode + close Json->concrete cast hole (ADR-048/049)
- Merge branch 'master' into rationalise-tests
- **config**: Fold master's from-json.lin into config/decode + tests
- Merge fix-is-objecttype-soundness: is <ObjectType> checks required fields (ADR-050)
- Merge branch 'master' into rationalise-tests
- Merge fix-generic-type-aliases: bind type params when resolving generic alias bodies
- Type with named aliases instead of Json; add per-project READMEs
- Merge literal-types: singleton string-literal types (ADR-051)
- Merge branch 'master' into examples-proper-types
- Merge branch 'master' into serve-impl

# Conflicts:
#	examples/web-server/handlers.lin
#	examples/web-server/main.lin
#	examples/web-server/router.lin
- Merge fix-multiline-union: multi-line tagged-union type bodies (spec §18 form)
- Merge branch 'master' into serve-impl
- Merge fromjson-strlit: fromJson validates string-literal field values (ADR-052)
- Merge branch 'master' into imported-types

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into fix-map-closure

# Conflicts:
#	crates/lin-codegen/src/codegen/call.rs
#	crates/lin-ir/src/ir.rs
#	docs/DECISIONS.md
- Merge branch 'master' into fix-empty-obj-infer

# Conflicts:
#	crates/lin/tests/integration.rs
#	examples/web-server/handlers.lin
#	examples/web-server/router.lin
- Merge branch 'master' into fix-empty-obj-infer
- Merge is-deep-validation: deep type validation for is <ObjectType> (ADR-053)

# Conflicts:
#	docs/DECISIONS.md
- Merge generics Phase 0: monomorphized generic function values
- Merge branch 'master' into fix-map-closure

# Conflicts:
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge spec-is-has-semantics: correct is/has object-type semantics (ADR-054)
- Merge branch 'master' into std-process

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into fix-map-closure

# Conflicts:
#	docs/DECISIONS.md
- Merge adr-backfill-v2: backfill ADRs 056-059, tick completed TODOs
- Merge branch 'master' into fix-map-closure

# Conflicts:
#	docs/DECISIONS.md
- Merge generics Phase 3.5: harden single-module monomorphization
- Merge branch 'master' into fix-map-closure
- Merge branch 'master' into std-time
- Merge branch 'master' into fix-map-closure
- **ffi**: Commit libmathlib.a, test FFI in Lin (no Rust), run in CI
- **processes**: Rework single-file demo into a real task-runner project
- **result**: Rework single-file demo into a form-validation pipeline
- Merge branch 'master' into examples-test-structure
- Update devcontainer
- Merge branch 'master' into examples-test-structure
- Merge pull request #2 from Lin-Language/fix-asan-stale-runtime

Fix ASan stale-runtime link failures + README positioning
- Merge remote-tracking branch 'origin/master'
- **devcontainer**: Install libzstd-dev for LLVM 22 linking
- Merge branch 'master' into examples-test-structure
- Merge branch 'master' into int-literal-fix
- Merge perf-intrinsics: append/prepend/groupBy runtime intrinsics (TODO #597, #600)

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into stdlib-doc-fixes
- Merge branch 'master' into worktree-agent-aa167fe2dcdba8e40
- Phase 4 cross-module generic instantiation (Steps A+B)
- Merge branch 'master' into worktree-agent-aa167fe2dcdba8e40

# Conflicts:
#	docs/DECISIONS.md
- Merge generics Phase 4: cross-module generic instantiation (infrastructure)

Generic functions defined in an IMPORTED module are now monomorphized in the
importing module's lowering (the importer holds the full TypedModule for each
import, so it can clone+specialize the generic body and re-home its free refs).
Covers cross-module identity and the higher-order map shape; specializations are
native/unboxed (id$Int32 = 'define i32 ...(i32)'). See ADR-063.

Verified by me on this worktree's own base (9d1dcc4):
- cross-module id$Int32 native, zero boxing, correct output; 4 cross-module
  generic integration tests pass.
- no-op invariant HOLDS: array_pipeline AND calc IR byte-identical between merge
  HEAD and pure-master built in the same worktree (an earlier 'violation' was a
  cross-checkout stale-build artifact, not real).
- integration 333/0 (3 clean runs; 1 flaky fs/http cleared on re-run);
  stdlib+examples 59 files pass; array_pipeline runtime neutral, output correct.

DEFERRED (follow-up): converting stdlib map/filter/reduce to generic — the
lin_for closure-callback ABI passes TaggedVal*, so per-element boxing survives
generic signatures. The array_pipeline boxing payoff needs callback-ABI
specialization, the next increment. stdlib stays Json-typed for now.
- Merge branch 'master' into fix-array-allocate-filled
- Merge fix-concat-uaf: concat retains copied elements, fix use-after-free (ADR-064)
- Merge generics Phase 4.5: element-type-aware flat array write path
- Merge branch 'master' into docs/site

# Conflicts:
#	.gitignore
- Update guidance around git stash
- Phase 4.5b: flow-type intermediate alloc element type for flat arrays
- Merge branch 'generics-stdlib' into worktree-agent-a11f2fc16c4dc44b7
- Phase 6-pre: bind T=Json for Json args + safe import monomorphization of unbound TypeVars (ADR-066)
- Merge branch 'generics-stdlib' into worktree-agent-a090861c3ed333683
- Phase 6: genericize array.lin accessors at/set/indexOf (ADR-067)

Type-safety win for the 3 direct-index accessors (tag-aware both ways, no new
alloc, representation-consistent for flat+tagged+Json). map and all builders
remain Json: their per-element value flows through the opaque closure-callback
ABI which boxes it, so a flat U[] reader would get garbage — blocked on Phase 5b
(unboxed closure ABI). Numerics need <T:Numeric> constraints Lin lacks;
for/while/iter take iterables not T[]. See ADR-067.
- Merge branch 'generics-stdlib' into worktree-agent-a9ce0a16073f8a3cc
- Phase 5b (partial): route map/filter/reduce through typed intrinsics + latent-bug fixes (ADR-068)

Perf-neutral at -O2 (the 1.64x was a debug-build artifact, corrected in the ADR),
but lands 3 real correctness fixes — curried-callback codegen (i=>()=>i returned
garbage), malformed loop phi back-edge, and flat-read-on-tagged-array corruption —
plus representation-safe flat-output intrinsic routing as the foundation for the
real zero-box win (blocked on generic map/filter/reduce + filter flow-narrowing,
Phase 6-round2). Verified: array_pipeline correct + neutral, curried callback
correct, integration 355/0, stdlib+examples 59/59, ASan-clean.
- Phase 6-round2: zero-per-element-box map/filter/reduce pipeline (~12x at -O2, ADR-069)

THE MILESTONE PAYOFF. Generic map/filter/reduce + a capture-less-lambda inliner
in lower_map/filter/reduce: a monomorphic combinator chain
range(0,n).map(...).filter(...).reduce(...) now compiles to fully unboxed flat
loops (flat get/push, native arith, scalar accumulator through the phi) — no
per-element boxing, no closure indirection.

Verified independently (interleaved release min-of-11): array_pipeline
169ms → 14ms (~12x at -O2), identical output 1892804906. Integration 357/0,
stdlib+examples 59/59, ASan-clean (incl. the inliner's unboxed-element RC).
Capturing lambdas + stored-fn callbacks correctly keep the closure path.

R1 (examples/report union narrowing) solved by idiomatic match helpers; R2
(sortBy/minBy Json combinators) kept on non-generic _mapJ/_filterJ/_reduceJ
helpers. Supporting fixes: cross-module specialization for imported modules'
own generic calls; repoint_call_native return re-coercion.
- Land zero-per-element-box map/filter/reduce pipeline (~12x at -O2, ADR-069)

The generics milestone payoff: generic map/filter/reduce + capture-less-lambda
inliner make a monomorphic combinator chain compile to fully unboxed flat loops.
Verified: array_pipeline 168ms→14ms (~12x at -O2, interleaved release), identical
output; integration 358/0; stdlib+examples 59/59; ASan-clean (incl. object-array
filter). Includes the borrowed-element retain fix (ADR-069 R2) preventing a
double-free when filter pushes a borrowed source element into a tagged result.

NOTE: the 'segfault' that previously parked this work was traced to STALE
.lin-cache contamination — the cache held std/array's pre-generic Json signature
for filter/map, so call sites boxed the array against the stale Json param type
while the generic body read it raw. With clean caches the code is correct. A
follow-up should make stdlib signature changes invalidate dependents' .lin-cache
(stdlib is include_str!'d, not part of the cache key) — a real latent cache bug,
independent of this work.
- Merge remote-tracking branch 'origin/master' into feat/await-error-enforcement
- Merge branch 'feat/await-error-enforcement'

# Conflicts:
#	docs/DECISIONS.md
- Merge ADR consolidation: DECISIONS.md 70→50, repoint cross-references
- Capture // comments on a side channel
- Add Stmt::span() accessor
- Preserve comments in the formatter (reverse ADR-040)
- Lin fmt: wire comment side channel + comment-preservation tests

format_source (cmd/fmt.rs) and the integration fmt() helper now grab the
lexer comment side channel and call Formatter::with_comments. Adds tests:
- test_fmt_preserves_leading_comments (top-level + in-block)
- test_fmt_preserves_trailing_comments (one canonical space)
- test_fmt_comments_idempotent (mixed fixture)
- test_fmt_corpus_idempotent_and_comments_preserved (formats every
  stdlib/*.lin + examples/**/*.lin twice: pass1==pass2 and // count
  unchanged).
- Flat else-if chains + preserve inline branch comments
- Merge remote-tracking branch 'origin/master' into feat-replace-mocking
- Merge branch 'master' into feat-replace-mocking
- Merge branch 'master' into worktree-agent-aa26d5141b07bd505
- Merge branch 'docs/spec-adr-reconcile'

# Conflicts:
#	docs/SPECIFICATION.md
- Merge std/yaml and std/jq stdlib modules
- Add cross-language comparison suite (Lin vs Go/Rust/Python/Node)
- Merge fix-check-imports: lin check resolves imports

Pre-existing bug: lin check called check_module directly without resolving
imports, silently passing import-dependent type errors. Now routes through
lin-compile's shared import-resolving front end (also surfaces warnings).
Verified: full suite green (flaky http aside), regression fails pre-fix.
- Merge fix-formatter-bare-lambda: never emit paren-less lambda outside arg position

Pre-existing bug: lin fmt stripped parens from single-untyped-param lambdas,
producing 'x => x' which is invalid outside argument position (ADR-007), so
formatter output no longer parsed. Now always parenthesises (round-trip safe).
Verified: full suite green (flaky http aside), regression fails pre-fix.
- Merge fix-parallel-promises: parallel() handles already-spawned promises

Pre-existing memory-safety bug: lin_parallel assumed every array element was
a thunk closure and read the closure layout (cap_desc@40) off each element;
a TAG_PROMISE element made cap_desc garbage -> misaligned deref / abort in
env_is_transferable (transfer.rs). Now dispatches on element tag: thunks spawn,
already-spawned promises are awaited and their value deep-copied (user keeps the
promise). Order preserved.

Verified: full suite green (flaky http aside), ASan clean (40/40 incl. the
promise-array double-free path), regression fails pre-fix with the abort.
- Add Go to comparison suite + provision Go in devcontainer; fix Lin Dijkstra data structures
- **dijkstra**: Scale graph to N=4000 (~33k edges); derive target from node count
- Merge templating: minijinja engine + layout system

Replaces the hand-rolled ${} substituter with minijinja and adds a file-based
layout system ({% extends %}/{% block %}/{% include %}) via path_loader.
See ADR-073 and ADR-074.
- **compare**: Scale recursion/parallel/pipeline so the real cross-language gap shows
- Merge feat/streams: Stream<T> + std/iter unification (code)
- Merge docs/streams: ADR-073/074/075 + SPEC + STDLIB (docs)

# Conflicts:
#	docs/DECISIONS.md
- Merge feat/streams-and-iter: Stream<T> + std/iter unified combinators

- Stream<T>: opaque affine resource, .drain()/.promise(), CAP_MOVE, fault isolation
- std/iter: unified combinators dispatched on receiver (eager arrays / lazy streams)
- Affine soundness fix: consume keyed off dispatch (closes promise/linesMax/close UAF holes)
- ADR-075/076/077, SPEC §18.7/§27.9, STDLIB + docs-site (std/iter, std/stream pages)
- Migrate combinator imports to std/iter (post-merge)
- Merge perf-inline-flat-reads: inline flat scalar-array reads (~3.6x dijkstra)
- **compare**: Add interp — a second generalized (real-algorithm) benchmark
- Merge feat/compress: std/compress streaming codecs + std/archive tar splitting

- std/compress: gunzip/gzip/inflate/deflate lazy streaming byte-adapters (flate2).
- writeStream is now a RAW sink (binary-safe); new writeLines for line-delimited output.
- std/archive: untar((meta,data)=>…) terminal with per-entry constant-memory sub-streams,
  manifest() listing, files() buffered entries. Sub-stream is sync-only (documented).
- examples/streams extended with a multi-file tar.gz extract + manifest demo.
- docs-site pages for std/compress and std/archive; STDLIB/SPEC/DECISIONS updated.

Verified: cargo test --workspace green; lin test stdlib/ examples/ 67/67; example
runs end-to-end (byte-identical extraction); ASan clean on stream/archive paths.
- Merge branch 'master' into fix/parens-block
- Merge perf-single-alloc-obj: single-allocation LinObject (header+entries in one block)
- **report**: Read CSV input from a streaming .tar.gz; revert streams demo
- Merge perf-construct: drop dead string_release on immortal interned object keys

Runtime-neutral hygiene (the immortal-check release is a predicted no-op
call, not a real cost) but removes ~4 emitted calls per object-literal IR
and trims the construction/field-read/match-test code paths. Sound:
compile_string_lit keys are immortal (refcount == IMMORTAL_RC), so neither
the release nor object_set*'s key inc_ref ever changes a refcount.
- Merge branch 'master' into fix/match-parens
- Merge branch 'fix/match-parens'
- Stop the formatter silently miscompiling (parens + generics)
- Canonicalize stdlib/examples/benchmarks; gate fmt in CI
- Layout rules — chain threshold, blank-line preservation, no trailing commas, recursive JSON, arg/lambda layout, comment hoist
- Re-sweep stdlib/examples/benchmarks under new layout rules
- Reject trailing commas in array/object literals (Rule 3)
- Respect author newline choice for if/function-body/2-chain (Rules A/B/C)
- Re-sweep stdlib/examples/benchmarks under author-newline rules (A/B/C)
- Merge master into feat/fmt-sweep; resolve fmt + re-sweep under author-layout rules

Master advanced ~30 commits (streams, jq/yaml stdlib, benchmark comparison
suite, and d6e7bdb "never emit paren-less lambda outside arg position").

Conflict resolution:
- formatter.rs: took master's always-parenthesise-lambda-params rule (round-trip
  safe; bare `x =>` is only legal in argument position, ADR-007) AND kept this
  branch's generic `<T>` emission — `(x) => …` and `<T>(…) => …` both correct.
- examples/config/main.lin, stdlib/array.test.lin: took master's pristine layout;
  re-swept below.

Re-swept all stdlib/examples/benchmarks from the merged tree under the
author-layout rules (preserve author newline choice for if / function body /
2-chain; >2-chain always multiline; recursive JSON; no literal trailing commas).
Master's new files contained literal trailing commas the branch parser now
rejects, so added LIN_FMT_ALLOW_TRAILING_COMMA — an escape hatch letting `lin fmt`
parse legacy files to strip their trailing commas; normal compilation still
rejects them.

Updated 5 formatter test expectations to the parenthesised-lambda form.

Verified: 63/63 stdlib+examples, 26/26 fmt tests (incl. corpus type-check gate),
fmt --check clean, workspace green (modulo the known-flaky localhost http test).
- Preserve radix-prefixed integer literals (0x/0b/0o)
- Test-suite array rules — close-paren on own line, array-element comments, blank between tests
- Re-sweep stdlib/examples/benchmarks under test-suite array rules (i/ii/iii)
- Re-sweep from master originals — fix stale comment-migration corruption
- Merge branch 'master' into feat/fmt-sweep

# Conflicts:
#	benchmarks/compare/dijkstra/dijkstra.lin
#	examples/web-server/handlers.lin
#	examples/web-server/handlers.test.lin
#	examples/web-server/integration.test.lin
#	examples/web-server/template.test.lin
#	stdlib/array.lin
#	stdlib/array.test.lin
#	stdlib/template.lin
#	stdlib/template.test.lin
- Over-budget test(name, () => [...]) breaks the body, not the arg list
- Re-sweep stdlib/examples/benchmarks (over-budget test-lambda layout)
- Multi-call arrays multiline, bare arg-lambdas, preserve author parens
- Re-sweep stdlib/examples/benchmarks (array/lambda/paren fixes)
- Respect author layout — implicit else null, multiline literals, close-paren glue
- Re-sweep (author-layout: else-null, multiline literals, close-paren)
- Preserve author lambda-body newline on inline fast-paths
- Re-sweep (preserve author lambda-body newline)
- Merge remote-tracking branch 'origin/master' into feat/fmt-sweep

# Conflicts:
#	stdlib/stream.lin
#	stdlib/stream.test.lin
- Re-sweep on latest master (compress/archive/parens-block); fix trailing-comma test
- Keep trailing comment on a single-line array element; omit else null on block tail
- Merge remote-tracking branch 'origin/master' into feat/fmt-sweep

# Conflicts:
#	examples/streams/main.test.lin
- Re-sweep on latest master (single-alloc LinObject, report tar.gz demo)
- Respect match-arm body newline; refine array-multiline to >1 call; keep element/val-array comments
- Merge feat/fmt-sweep: comment-preserving formatter + full layout rules

Reverses ADR-040 (formatter now preserves // comments), hardens the formatter
against silent miscompiles (generics, grouping parens, postfix-base parens), and
adds the full layout ruleset: chain threshold, author-newline preservation for
if/function-body/2-chain/match-arm bodies, blank-line preservation, recursive JSON,
no trailing commas (parse error), arg-list/lambda layout, opt-in column alignment
for match arms and trailing comments, and a comment+run-equivalence gate.
Swept stdlib/examples/benchmarks; CI runs lin fmt --check.
- Add Format command + DocumentFormattingEditProvider
- Vscode Format command + DocumentFormattingEditProvider
- Merge feat/static-obj-construct: inline scalar-only object literal construction

Phase 1 of static-record layout. No-spread object literals whose fields
are all concrete scalars get inline LinObject entry stores instead of
per-field lin_object_set_fresh calls. +6.7-7.0% on a 20M-object scalar
record construction microbench; RC-trivial (scalars need no retain,
immortal keys no inc_ref, alloc(N) means no grow so entries never move);
LinObject byte-identical so all consumers unchanged. ASan-clean across
read/eq/spread/nested/toString/keys + churn + calc/config examples.
- Phase B: raise stdlib test coverage (tty, signal, net TCP, io, process, http, bytes)

Add colocated tests for the two previously-untested modules (tty, signal) and
raise coverage on net/io/process/http/bytes. Syscall-bound functions are tested
only on safe, deterministic paths; blocking signal.waitSignal is intentionally not
exercised live (covered by a Rust unit test). Test files only.
- Hash is generic over its input type — hash = <T>(x: T): String
- Phase C: hash is generic over its input type (<T> instead of Json)
- Merge feat/static-obj-rc: inline object construction for RC-typed fields (Phase 2)

Extends inline object-literal construction from scalar-only to concrete heap
fields (Str/Array/Object), with one lin_rc_retain per heap field mirroring
the runtime set_fresh->retain_tagged_payload exactly. Function fields excluded
(retain is a no-op for TAG_FUNCTION) and fall back to the runtime path.
+7.6-9.3% on a 10M-object RC-field construction bench; ASan-clean across
shared-reference build/free churn + full example corpus; LinObject byte-
identical so all consumers unchanged.
- Phase F: ADR-078 — reject Rust->Lin stdlib migration on pilot evidence
- Revert "Phase F: ADR-078 — reject Rust->Lin stdlib migration on pilot evidence"

This reverts commit 46f228b145959c0b79ae87c8f85f30a1541ae689, reversing
changes made to a8d343bd355b25e0fce766404ce9a6484918aec8.
- Fix int-element widening in mixed flat array literals
- JSON test reporter, toJson serializer, and VSCode Test Explorer
- Merge perf/string-charcode: O(1) byteAt string primitive (fixes O(n²) Lin-side scanning)

charCode/codePointAt are O(n) per call (chars().nth walks UTF-8 from the start),
making a pure-Lin loop over 0..length(s) O(n²) — the real cause of the ~6-10x
self-host stdlib slowdown. Adds lin_string_byte_at: an O(1) raw UTF-8 byte load
(same byte-index space as the existing char_at), exposed as std/string.byteAt.
codePointAt/charCode left codepoint-correct and O(n). Path pilot: worst-case
indexOf 304x→10.6x vs native; short-string 2.7x. ASan-clean at all boundaries;
460 cargo + 68 runtime + 69 lin test green.
- Merge perf/byteat-inline: inline lin_string_byte_at (+20%)

byteAt is a hot O(1) per-byte accessor in Lin-side string scanning; intercept
the direct 2-arg call in codegen and emit the bounds-checked indexed load inline
(flat-array-read treatment, ADR-069) instead of a non-inlinable staticlib call.
+20% on a byteAt scan bench. ASan-clean at all boundaries; first-class/partial
byteAt falls through to the runtime fn. 463 cargo + string tests green.
- Structured expected/actual in test diffs + cancellable palette runs
- Unify formatter into single comment-preserving format_source
- LSP completion from imports, test output recording, portable coverage link
- Substring negative indices + optional end
- Number as a zero-cost numerically-bounded generic type
- Devcontainer lock, remove old docs
- Merge fix/lsp-cyclic-import-guard: cycle guard + stdlib list sync
- Merge fix/runtime-ffi-panic-safety: panic-safety at FFI boundaries
- Merge fix/parser-hang-formatter-comma: parser hang guard + formatter partial-app comma
- Merge fix/rc-elide-liveness: sound RC elision (post-dominance + liveness gate)
- Merge fix/codegen-tags-uint64: shared tag constants + Float32/64 tag + UInt64 signedness fixes
- Merge fix/cache-key-import-sigs: import-signature-aware cache key + version stamp
- Merge fix/codec-example-uint64: codec length prefix via push-coercion
- Merge branch 'master' into worktree-agent-a1568fdf4b5530e42
- Merge master: drop now-redundant lin-lsp std/ffi (already on master)
- Merge fmt fix: canonicalize docs-site/builder/markdown.lin (CI fmt --check drift)
- Merge branch 'master' into worktree-agent-ad28432b684a17eb9
- Merge stream-iter fix: pass trailing index arg to combinator callbacks (fixes macOS/arm64 misaligned-pointer abort)
- Merge branch 'master' into worktree-agent-a51c8dc8caf6ee194
- Merge macOS rpath support: @loader_path token + install_name fixup for vendored dylibs; cross-platform relocatability test (ADR-080)
- Merge perf/flat-array-write-inline: inline flat-scalar array PUSH/SET in codegen

~1.65x on the pipeline benchmark (109ms -> 66ms, now beats Rust 88 / Go 109);
no regression on the other 5 workloads. Mirrors the proven flat_array_get
read inline; cold grow/OOB paths defer to the runtime so behaviour is
byte-identical. RC-trivial (flat scalars carry no refcount). 493/493
integration tests pass; ASan-clean across grow paths, int/float, map/filter.
- Merge perf/union-discrimination: cheap StrLit discriminator for closed-concrete-union `is V`

When a match/is scrutinee's static type is a closed concrete union (every
non-Null variant a concrete object, no TypeVar/Json) discriminated by a StrLit
field, compile `is V` to a single field-read + value-compare instead of the
recursive lin_matches_schema validation. Removes the ~40% penalty that made
concrete-typed unions slower than :Json (up to ~10x on match-dominated code);
zero change on the benchmark suite (none use the eligible pattern). Field-
presence is deliberately NOT a discriminator (width subtyping makes it unsound);
those cases keep full MatchesSchema. 499 integration tests pass, ASan-clean.

Enabling change for the 'precise types are the fast path' direction (pairs with
future sealed/literal-discriminant records).
- Stage 1 sealed scalar-record struct layout (checkpoint, gates not yet run)
- Add RAPTOR journey-planner port + cross-language benchmark

Port of planarnetwork/raptor (GTFS journey planner) to Lin, Go, Rust,
Python and Node.js under benchmarks/compare/raptor/. Node is the golden
reference (faithful type-stripped copy of the TS); the other four are
checked against the same ~40 unit tests it passes.

- Full journey planner + transfer-pattern subsystem, all unit tests green
  (node 48, go 48, rust 51, python 51, lin 9 files / 48 cases).
- GTFS loader + CLI runner per language; all five plan TBW->NRW over the
  real UK rail feed (gtfs.tar.gz) with byte-identical RESULT lines.
- Complex-query benchmark (bench.sh + per-language bench): 24 group-station
  queries + next-20 range queries, load/query timing split, order-independent
  correctness digest agreed by all languages.
- LIN_ISSUES.md: six Lin language/stdlib problems found while porting, each
  with a minimal repro (two correctness bugs, an Int64 widening footgun, the
  O(n) Json-map / missing stable-sort perf gap, a Json+null semantics gap).

Lin notes: a stable merge sort replaced an O(n^2) insertion sort that made
the full feed appear infeasible; loader streams the CSV; scanTransfers guards
missing keys to match JS NaN-skip semantics.
- Merge branch 'master' into docs/sealed-records-design
- Merge fix/lin-closure-var-if: closure-local var written in if persists past join
- Merge branch 'master' into docs/sealed-records-design
- **records**: Add record-access-bound cross-language workload + fix sealed-record TCO self-call
- Merge fix/lin-imported-var-mutate: imported-module top-level var mutator
- Merge fix/lin-int-widening: mixed Int32*Int64 widens the Int32 operand
- Merge fix/lin-json-map-semantics: dynamic Json arithmetic faults on non-numeric operand (#5) + hashed-object proposal (#4b)
- Merge fix/lin-ergonomics: actionable ';' diagnostic + CLI args regression coverage

# Conflicts:
#	crates/lin/tests/integration.rs
- **raptor/lin**: Use stable std/array.sort; drop workarounds for fixed bugs
- Merge fix/lin-if-else-in-parens: parse wrapped if/else inside parens (LIN_ISSUES #7)
- **raptor/lin**: Remove bug-era workarounds now the language fixes landed
- Merge branch 'master' into docs/sealed-records-design (pre-merge sync)

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge sealed-records Stages 0.5–2: unboxed struct layout for named records

Named record types (type T = {...}) now get an unboxed, constant-offset
struct representation instead of the boxed string-keyed LinObject, while
type COMPATIBILITY stays structural (a wider/Json value projects into a
fresh sealed copy at the boundary, non-mutating).

- Stage 0.5 (c061ec1): inert  marker on Type::Object carried
  through resolution; manual PartialEq ignores it so inference/narrowing/
  compat are unchanged. Cache format bumped 1→2.
- Stage 1 (d15f5c2): all-scalar sealed records → packed heap struct; ~83x
  faster field access vs boxed on an access-bound loop.
- Stage 2 (44969a6): heap-field records (String/Array/nested) via a per-type
  field descriptor in the struct header driving per-field RC at every drop
  site; ~5.9x vs boxed; ASan-clean.
- records benchmark (424ddde): record-access cross-language workload; ~5.7x
  sealed-vs-Json in Lin. Surfaced + fixed a TCO self-call heap-corruption bug.

std/test migrated (Assertion now returns Json) — the one corpus type that
used a named type as an open extra-field carrier (the §2.2.2 lossy-projection
semantic). Arrays of sealed records (Stage 3) and stack alloc (Stage 4) are
follow-ups. Design reference: docs/SEALED_RECORDS_DESIGN.md (to become an ADR +
spec edits, then deleted). 532 tests + 71 corpus green, ASan-clean.
- Merge master into feat/sealed-record-arrays (pre-merge sync)
- Merge sealed-records Stage 3: contiguous unboxed arrays of scalar records

A MyType[] of an all-scalar sealed record is now a LinArray of contiguous,
header-less packed element payloads (new elem_tag 0xFE; element stride +
field descriptor in trailing LinArray fields, leaving flat/tagged offsets
0/4/8/16/24 untouched). The array owns its elements, so there is NO
per-element refcount; arr[i].field is a constant-stride GEP+load (fused
SealedArrayFieldGet), not lin_array_get + lin_object_get per element.

Measured ~87x vs a boxed Json[] on an access-bound field-sum loop;
ASan-clean across build/index/drop cycles. Scalar-element only — arrays of
heap-field records (Person[]) stay boxed (Stage 3b, plumbing in place but
deferred pending its own ASan campaign). Fast: index-read/construct/length/
push/index-set/drop; boxed-fallback: Json boundary, ==, toString, combinators.

539 tests + 71 corpus green. Two RC bugs (materialized-arg leak, owned-
registration double-free) found and fixed under ASan during development.
Stage 4 (stack-alloc non-escaping records) is the next target.
- Merge branch 'master' into fix/lin-hashed-object
- Merge fix/lin-hashed-object: lazy O(1) hash side-index for large Json objects (RAPTOR #4b)

Large Json objects (>=16 entries) gain a lazily-built open-addressing hash
side-index for O(1)-average key lookup, removing the O(n^2) dictionary wall.
Assoc-list entries stay the source of truth; index fields appended at offset
>=24 so the codegen MakeObject ABI is untouched. Index stores only u32 slots
(no refcounted pointers), every probe hit reconfirmed by key-eq.

- RAPTOR PREP index-build ~145s -> ~27s; cross-language digest unchanged
  (group=26203913 range=773022892 journeys=139)
- microbench 16k-key build 142ms -> 0.7ms (O(n^2) -> O(n))
- fuzz/oracle test vs linear scan across the threshold, ASan-clean
- ADR-081 records the design; implemented proposals retired
- Merge fix/stdlib-collection-generics: Category 1 — element generics for std/array + std/iter
- **raptor**: Introduce named record + union types for fixed-shape data
- Merge cleanup/raptor-typed-records: named record + union types for the RAPTOR Lin port
- Ignore tmp
- Merge branch 'master' into worktree-agent-a3f5ae071b012b4eb

# Conflicts:
#	crates/lin-codegen/src/codegen/boxing.rs
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-a3f5ae071b012b4eb
- Merge branch 'worktree-agent-a3f5ae071b012b4eb'

# Conflicts:
#	docs/proposals/stdlib-json-typing-audit.md
- Merge master into docs/sealed-records-adr (resolve ADR number collision)
- Merge ADR-083 sealed records + spec 5.9.1; retire design doc

Promote the shipped sealed-records work (Stages 0.5/1/2/3) into the permanent
record: ADR-083 in DECISIONS.md, SPECIFICATION 5.9.1 (sealed named records +
lossy projection + the open-carrier semantic change), Error noted as not-sealed.
Delete docs/SEALED_RECORDS_DESIGN.md; code-comment refs repointed. Renumbered
082->083 to avoid collision with the index-signature ADR-082 that landed on
master concurrently.
- Merge sealed-records Stage 4: stack-alloc + RC-emission suppression

Non-escaping all-scalar sealed records are stack-allocated, and — the key that
makes it a win — Retain/Release EMISSION is suppressed in lowering for values
the escape analysis proves stack-resident, so the no-op RC calls vanish from
the IR and the entry-block alloca SROA-promotes to registers.

lin_ir::escape (recovered + extended from the earlier Stage-4 prototype) is a
sound escape analysis: carry-class union-find over representation-preserving
aliasing + self-tail-call arg<->param unification, fail-safe to heap on any
Return / container-store / closure-capture / repr-changing-coerce / unknown
retaining call. It marks non-escaping all-scalar sealed MakeObject stack=true
and deletes Retain/Release on the proven-stack-resident class.

records @step hot loop: 25 retain / 25 release / heap-alloc per iter -> 0/0/
reused alloca. Measured ~5.1x (mine) / ~6.1x (agent) vs current master, both
clean release runtimes interleaved — records now BEATS Go. ASan-clean over the
full corpus + escaping fixtures (returned/array-stored/closure-captured stay
heap, no use-after-return; high-N TCO no stack growth). 555 tests + 72 corpus
green. ADR-083 updated (stack-alloc reframed rejected->shipped). Heap-field
records stay heap (scope = all-scalar).
- Merge fix/nested-map-codegen: dispatch TAG_MAP on nested-map union index read/write
- Merge cleanup/raptor-map-types: type RAPTOR createRaptor index maps as { String: T } (O(1))
- Merge fix/stdlib-object-maptype: Category 2 — type std/object map producers + groupBy/countBy over { String: T }
- Merge feat/null-complement-narrowing: == null / is Null narrows T|Null to T in the complement branch
- Merge feat/defaulted-accessors: object.get + array.atOr defaulted accessors; RAPTOR cleanup; lin-ir Map monomorphization
- Merge fix/is-generic-typevar: substitute is-pattern target type in monomorphization (silent-wrong-result fix)
- Inline match in map callbacks; retire obsolete ADR-004/014 workaround
- Fix empty array literal arg adopting flat-scalar param element type
- Fix empty object literal arg adopting Map param value type
- Merge feat/generic-push: generic push/append/prepend <T> + require annotation on empty literals

Closes the soundness hole where push(intArr, "str") type-checked. Bundles Phase 1
(empty-literal annotation requirement, ADR-084) — a hard prerequisite, since without it
an untyped [] is Never[] and generic push mis-stores. Fixes 4 representation bugs the
generic signature surfaced (literal-width clobber across args, concrete-object element
materialization, cross-module nested generic push inlining, Json-into-flat dynamic
dispatch). RC verified under ASan (no UAF/double-free; leak count identical to master)
+ debug underflow guard clean on 46k-push churn. ADR-085.
- Merge feat/accessor-t-or-d: unify at/get to <T,D>(...): T|D (default's type independent of element)
- Merge chore/stdlib-typing-audit: type number/time/tty/env Json returns as their real T|Null / T|Error
- Merge fix/raptor-empty-literal-annotations: conform RAPTOR to empty-literal rule + generic push
- Merge feat/union-complement-narrowing: is X narrows the complement branch (generalizes Null-only narrowing)
- Merge branch 'master' into feat/generic-array-callbacks
- Merge feat/generic-array-callbacks: generic sort/sortBy/minBy/maxBy <T> callbacks

Closes the loose-Json callback hole on the remaining std/array sorting/selection fns:
sort = <T>(arr: T[], cmp: (T,T)=>Int32): T[], sortBy = <T>(arr: T[], keyFn: (T)=>Json): T[]
(Json-key fallback — heterogeneous pair array can't carry a 2nd type param), minBy/maxBy
= <T>(arr: T[], keyFn: (T)=>Number): T. Internal _merge* helpers genericized; buffers use
arrayAllocateFilled (flat T[] repr) to keep the monomorphized comparator reading packed
scalars. Mistyped comparators (wrong return type / explicit param type) and the element
type now flow through; the residual gap — T not back-inferred into UNANNOTATED comparator
params — is a pre-existing general inference limitation, tracked separately. 594 tests,
RAPTOR 9/9, fmt clean.
- Update lin engineer
- Merge fix/json-to-map-widening: reject unsound Json -> { String: T } coercion in trusted-stdlib path
- Merge fix/await-benchmark-narrowing: narrow await's T|Error in thread_pool/async_await benchmarks
- Merge fix/sealed-scalar-array-push: heap-corruption fix for record push into sealed scalar array

push(arr, {...}) where arr is a sealed all-scalar-record array (Pt[]) wrote a
boxed LinObject element (TAG_OBJECT, pointer-sized) into the contiguous
packed-scalar-stride buffer via lin_array_push → heap-buffer-overflow /
realloc abort. Stage-3 array tests missed it (literals only, never push).

Fix (codegen-only, intrinsics.rs Intrinsic::Push): when the receiver is a
sealed scalar-record array (existing sealed_array_elem gate), route to the
existing lin_sealed_array_push_struct_retaining (contiguous payload copy +
balanced RC) instead of the boxed-materialize tagged push. Heap-field record
arrays stay boxed (unchanged). 600 tests + 72 corpus green; ASan confirms the
overflow is gone, no new leak/UAF. 6 regression tests added.
- **dijkstra**: Rewrite to idiomatic typed index-signature maps (ADR-082)
- Merge fix/dijkstra-typed-map: rewrite dijkstra example to idiomatic typed index-signature maps (ADR-082), removing lin_object_set from user code
- Merge worktree-agent-a1112acbc79a0a331: enforce lin_* intrinsics are stdlib-only (ADR-086)

Gates lin_* compiler-intrinsic name resolution on Checker.allow_intrinsics
(set from is_stdlib + LIN_ALLOW_INTRINSICS test escape hatch) in infer_ident.
User code calling an intrinsic (e.g. lin_object_set) is now a hard type error
pointing at the stdlib equivalent. The dijkstra re-fix from this branch was
dropped in favour of master's existing typed-index-signature-map version.
- Merge branch 'master' into cleanup/raptor-scanstate-maps
- Merge cleanup/raptor-scanstate-maps: type RAPTOR bestArrivals/kArrivals as { String: Int64 }

Fidelity improvement (GROUP-neutral within noise — ~3k-key query-phase maps, not the
16k-key per-trip-scanned PREP indexes). bestArrivals -> { String: Int64 }, kArrivals ->
{ String: { String: Int64 } } via a typed ScanResults record. kConnections stays Json
(union-valued; a codegen/RC fault when typed is claimed but not yet reproduced — repro
to follow). 9/9 unit tests, run.lin gate exact, GROUP digest 26203913 unchanged.
- Remove projection-aliasing-uaf proposal (discussing inline instead)
- Fix projection use-after-free (val x = obj[k] held across container grow)
- Merge perf/scalar-sort-unboxed: inline unboxed scalar merge sort for capture-less literal comparators
- Merge ci/release-plz-automation: automated semver releases via release-plz (ADR-087)

- single workspace version → 1.0.0 (version.workspace across all 10 crates)
- release-plz.toml: release-PR flow, no crates.io, tag v{version}, grouped changelog
- reusable build-binaries.yml; release.yml rewired (rolling latest retained); release-plz.yml
- docs-site /changelog page + nav + docs.yml mirror
- install.sh installs newest stable release by default
- Fold streams/wordcount/indexed into report + fix stream failed-source Error handling
- Merge fix/typed-map-nested-field: widen record literal to { String: T } in nested field position; type http headers
- Merge branch 'master' into chore/rationalise-adrs

# Conflicts:
#	docs/SPECIFICATION.md
- Type the last Json dictionary (kConnections : { String: { String: Conn } })
- Merge cleanup/raptor-kconnections: type the last Json dictionary (kConnections)

kConnections : { String: { String: Conn } }, Conn = [Json, Int32, Int32] | Transfer
(tuple head stays Json — composite Json doesn't flow into the named Trip record).
The projection-aliasing UAF that previously blocked this is fixed, so it types cleanly.
Consumers converted from isTransfer boolean guards to match … is Transfer
(journeyFactory/graphResults/stringResults/run). Fidelity win (query-phase maps measured
perf-neutral); RAPTOR is now Json-dictionary-free except the createRaptor inputs +
getQueue return. 9/9 unit tests, run.lin gate exact, GROUP digest 26203913 unchanged.

NOTE: surfaced a separate codegen bug — a nested typed map passed through a Function-VALUE
call loses inner entries (Function type erases the map type). Worked around in query.lin by
calling completeJourneys directly instead of via a fn param. To be fixed separately.

# Conflicts:
#	benchmarks/compare/raptor/lin/scanResults.lin
#	benchmarks/compare/raptor/lin/types.lin
- Merge fix/generic-callback-param-inference: back-infer resolved generic T into unannotated callback params
- Merge fix/map-unbox-closure-abi: unbox Type::Map in closure-ABI wrapper
- Merge master into feat/sealed-combinators-3b (pre-merge sync)
- Merge branch 'master' into worktree-raptor-bench
- Sealed-records Stage 3b: heap-field element-array machinery wired + gate (kept scalar-only) + scalar index-set-in-callee fix

Investigated ungating arrays of HEAP-FIELD sealed records (String/Array/nested-sealed element
fields) to contiguous unboxed element buffers. Wired the full per-element-per-field RC lifecycle
through every transition and proved each ASan-error-clean on hand-written fixtures — but the corpus
ungate hit TWO language-level blockers, so the gate is kept SCALAR-ONLY (Stage 3a), fail-safe to
boxed Object[] for heap-field element arrays. Corpus stays 72/72, cargo test --workspace green,
fmt clean, dijkstra/calc/report ASan-clean.

Single-source-of-truth gate predicate `Codegen::sealed_array_elem_field_packable`, mirrored EXACTLY
by lower.rs `is_sealed_array_elem_field_packable` and monomorphize.rs `field_packed_scalar` (the gate
is multi-site). Flip a heap kind to `true` in all three to re-attempt the ungate.

Heap-field RC machinery wired (inert under the scalar-only gate via `has_heap`/`is_heap`/`needs_proj`
compile-time guards, so scalar codegen is byte-identical; correct when a kind is enabled):
- sealed_array_materialize_elem (whole-element read `val x = arr[i]`): retain each heap field after
  the payload memcpy (the fresh struct is a +1 owner; was +0 borrowed → would double-free on drop).
- sealed_array_elem_materializer (Json-boundary thunk): per-field RC for heap fields — free only the
  box SHELL for String/Array (borrowed inner), full tagged_release for nested-sealed (fresh inner).
  Mirrors sealed_materialize_to_object.
- MakeArray literal construct: retaining push (`lin_sealed_array_push_struct_retaining`) for a
  heap-field element array so the array owns its own +1 per heap field.
- IndexSet into a sealed array: project a representation-mismatched RHS into a fresh sealed struct
  before lin_sealed_array_set, releasing it after the set's retained copy.

FIX (reachable + tested, benefits the SCALAR Stage-3a path): `arr[i] = { .. }` over a scalar sealed
array INSIDE A CALLEE typed the RHS literal as an unsealed boxed object and passed it straight to
lin_sealed_array_set, which memcpy'd garbage from `box + SEALED_HEADER`. Now projected first.
New regression test test_sealed_array_index_set_in_callee.

STAGE 3b BLOCKERS (documented at the gate; need a LANGUAGE change, not codegen):
1. FIELD OMISSION — structural typing lets a literal omit a declared field (calc's
   `{ "kind": "lparen" }` as Token{kind,text}). Boxed reads missing key → Null; a packed element
   stores a NULL String pointer and a later read derefs it (string.rs:68, the 0x7 crash). The packed
   repr is strictly less capable, and omission is whole-program (the element TYPE can't gate it).
2. CONTAINER ROUND-TRIPS — dijkstra (no omission) still crashes: a Neighbor[] packed array stored
   into a boxed {String: Neighbor[]} map slot and read back, plus push of a packed struct into a
   boxed-read array — a boxed-vs-packed mismatch across the container boundary the one-level
   sealed-array Coerce gates don't cover.
Full ungate measured 72→61; String-only 72→63. Both sound on the boxed path; kept boxed.
- Merge branch 'master' into worktree-raptor-bench
- Merge master into feat/sealed-heap-3b (pre-merge sync)
- Merge sealed-records Stage 3b machinery + scalar index-set-in-callee fix

Stage 3b (contiguous unboxed arrays of HEAP-FIELD sealed records) is wired at
every lifecycle site (construct/whole-element-read/field-read/index-set/drop/
transfer + Json-boundary materialize) but the gate stays SCALAR-ONLY: a single
source-of-truth predicate sealed_array_elem_field_packable (types.rs), mirrored
in lower.rs + monomorphize.rs. The heap-field RC machinery is inert under the
scalar gate (compile-time guards keep scalar codegen byte-identical).

Heap-field arrays remain BOXED because a full ungate is blocked by LANGUAGE
semantics, not codegen (verified across 4 attempts): (1) field omission — push()
permits a record missing a required non-null field; a packed slot stores NULL
and crashes on read (boxed tolerates missing->Null); (2) container round-trips —
a packed array stored into a boxed map value and read back is a boxed-vs-packed
mismatch. Both need exact/sealed records forbidding omission, an open language
decision. Flip a kind to packable in all three predicates to re-attempt.

Also fixes a genuine SCALAR-path bug: arr[i] = {...} over a scalar sealed array
in a callee (RHS typed unsealed->boxed) memcpy'd garbage into the slot; now
projected first (test_sealed_array_index_set_in_callee). 575 tests + 72 corpus
green, ASan-clean (incl. dijkstra).
- Merge branch 'master' into worktree-raptor-bench
- Merge master into fix/record-field-omission (pre-merge sync)
- Merge fix/record-field-omission: close field-omission soundness hole

A value of a named record type must have ALL the type's required fields.
Direct annotation already rejected omission, but the GENERIC call path did not:
push(toks: Token[], { kind }) — omitting required text:String — type-checked,
then reading toks[i]["text"] SEGFAULTED (null-deref, the missing String field
is a NULL pointer). Root cause: collect_and_save_subs_no_clobber (pattern.rs)
silently CLOBBERED the canonical TypeVar binding (T=Token from arg0) with the
omitting item's narrower type {kind} when they conflicted, so the arg-compat gate
then trivially passed {kind} vs {kind}.

Fix: keep the canonical binding when the candidate omits a required (non-null)
field the existing binding has (new omits_required_field guard), so the arg-compat
gate rejects the deficient item with a clear error. EXTRAS / width-subtyping are
fully preserved (only a MISSING required field trips the guard — extras never do),
as is numeric-widening-into-T inference. Omission is now a clean compile error,
not a segfault. calc lexer's 2 omission sites fixed ({kind:lparen}→add text).
570 tests + 72 corpus green. Prereq for sealed-records (packed layout needs the
no-omission guarantee).
- Merge master into fix/sealed-out-of-shape-access (pre-merge sync)
- Merge fix/sealed-out-of-shape-access: sealed out-of-shape field read → Null, not panic

Reading a field NOT in a sealed record's shape (p["wisdom"] where p: Person and
Person={name,age}) crashed codegen (panic 'sealed_field_layout: field not in
record') instead of following safe-access semantics. A sealed record holds
exactly its declared fields (extras stripped on assignment), so a statically-
absent field is provably missing → Null (spec §6.1), matching the checker's
existing warning and the boxed missing-key→Null behavior.

Fix: literal-key Index on a sealed record checks fields.contains_key and emits
Const::Null for an absent field (lower.rs); codegen field-get + sealed-array
field-get guard before sealed_field_layout, returning null_value_for(result_ty)
(data.rs). Dynamic-key p[k] on a sealed record (also crashed) now materializes
to a boxed LinObject for the dynamic lookup, RC-balanced. ASan-clean; 574 tests
+ 72 corpus green.
- Merge master into feat/intersection-types (pre-merge sync)
- Merge feat/intersection-types: record intersection & syntax

type OldPerson = Person & { "wisdom": Boolean } — & on record types produces a
record with the UNION of both operands' fields. Type-level only: resolves to a
plain Type::Object at resolution time, no codegen/IR change. & binds tighter than
| (TS convention); left-assoc; record-only (non-record operand = error); same-key
conflict with differing types = error, same type dedups. named=sealed inherited
via expand_named_body (a type T = A & B value has exactly the merged fields,
extras projected, omission rejected). Author's Person/OldPerson/sayHello example
builds + runs (width-subtyping into Person works). Formatter round-trips A & B.
SPECIFICATION §5.4 + ADR-061. 583 tests + 72 corpus + fmt green.
- Merge fix/dynamic-json-arith-null: route Json-operand arithmetic through null-safe tagged path (RAPTOR #5)
- Merge branch 'master' into worktree-agent-ad27e84dc6309cb94
- Merge master into feat/repr-pass-stage1 (pre-merge sync)
- Merge repr-pass Stages 1-2: carry.rs extraction + repr.rs observer

Stage 1: factor the union-find carry-class machinery out of escape.rs into a
shared crates/lin-ir/src/carry.rs (UnionFind, coerce_is_carry, carry-edge +
TailCall classifiers). escape.rs delegates to it; stack-alloc set bit-identical.

Stage 2: new crates/lin-ir/src/repr.rs — the representation lattice
(Unknown/Packed(Layout)/Boxed(Inner)/FlatScalar/Bottom, with the key
Boxed(WrapsPacked) keep-packed-by-pointer state the type system can't express)
+ analyze(func)->Vec<Repr> (single-pass union-find over carry classes, seed at
producers, lattice-join, fail-safe Boxed). Runs after monomorphize+lower, before
rc_elide, in both main + import pipelines. PURE OBSERVER — nothing consumes the
table yet. The Stage-2 ORACLE (debug-only): asserts the computed repr AGREES
with the existing type-driven predicates at every decide/assume site — GREEN
corpus-wide + across 588 tests, proving the analysis reproduces today's
decisions before Stage 3 swaps the decision source. Three analysis gaps found +
reconciled (all conservative-analysis bugs, no latent codegen bug). verify()
soundness gate also present (debug). No behavior change; ASan corpus clean.

Design blueprint: docs/REPR_PASS_DESIGN.md (working ref, →ADR once landed).
588 tests + 72 corpus green.
- Merge repr-pass Stage 3: codegen trusts func.repr at DECIDE/ASSUME sites

Behavior-preserving subset (byte-identical, oracle-proven): LinFunction gains a
repr: Vec<Repr> side-table; codegen reads func.repr_of(temp) / threaded arg_reprs
instead of re-deriving representation from the Type at MakeObject, MakeArray
(sealed gate), Push, FieldGet, SealedArrayFieldGet, and Index (sealed-array +
sealed-record-dynamic-key). The Stage-2 oracle is strengthened to BIDIRECTIONAL
(predicate <=> repr) at the swapped sites; verify() is now load-bearing (debug
panic on any repr/opcode mismatch). 588 + 72 green; corpus output byte-identical
vs Stage-2 base (LLVM IR diffs only in HashMap decl-emission order); ASan clean,
leak summaries identical to base.

NOT YET done (folds into Stage 4): moving coercion insertion into the pass,
swapping IndexSet/eq/release, and DELETING the three-way predicate replication —
all entangled with the BoxKeepPacked machinery and the +1/Release ownership the
oracle doesn't yet cover. Representation is now decided in one place AT the
swapped sites; full single-owner completes with Stage 4.
- Merge branch 'master' into worktree-agent-a6b490e2efd99f615
- Merge master into feat/repr-pass-stage4 (pre-merge sync)
- Merge repr-pass Stage 4 (core): BoxKeepPacked/UnboxKeepPacked + scalar keep-packed Map round-trip

Part A (complete): two IR ops — BoxKeepPacked (wrap a still-packed LinArray*/
struct* into a TaggedVal by pointer, O(1), borrows inner, no materialize) and
UnboxKeepPacked (tag-check + payload ptr load + retain). use_def (liveness) +
interference (rc_elide) arms; codegen via box_array-by-pointer / unbox_ptr; repr
seeds BoxKeepPacked->Boxed(WrapsPacked), UnboxKeepPacked->Packed.

Part B (scalar sealed arrays): emit_map_set stores a Packed(sealed array) value
via BoxKeepPacked (the 0xFE LinArray* by pointer) instead of materializing via
sealed_array_to_tagged; sealed_array_project_from dispatches on elem_tag so a
keep-packed map slot is read back zero-copy (packed), a genuinely-boxed Object[]
takes the rebuild cold path. IR-proven: scalar {String: P[]} store emits
box_array, ZERO sealed_array_to_tagged. ASan-clean store/overwrite/drop (the
keep-packed borrow vs shell-release balances; map drop frees once). 589 + 72
green.

DEFERRED (regressed corpus when forced, correctly held): Part D heap-field-array
unlock (toString/Json/out-of-shape/filter boundaries still materialize element-
wise — need keep-packed wiring) and Part C predicate-deletion / full single-owner
refactor (high-risk multi-crate, unproven byte-identical). Two PRE-EXISTING bugs
found (both on master, orthogonal): {String: P[]} map-read captured into a for-
closure segfaults (match-narrow→capture lowering); std_array_for over that shape
link-errors. Stage 5 completes Part C/D.
- Merge repr-pass Stage 5: Part C (IndexSet/Release on func.repr) + ADR-062, retire design doc

Part C (partial, byte-identical): IndexSet RHS project-vs-verbatim and emit_release
shape now dispatch on func.repr (the proven representation) rather than re-deriving
from Type — extends single-owner to two more sites; sealed_repr_differs no longer a
representation-decide predicate. The lower.rs/monomorphize coercion-insertion mirrors
remain (deleting them needs a repr.rs STEP-4 coercion-insertion pass, deferred rather
than relocated unsoundly). Byte-identical run-equivalence vs Stage-4 base; oracle +
verify hold.

Part E: the representation-pass design is now ADR-062 in DECISIONS.md (lattice,
single-owner principle, Boxed(WrapsPacked) keep-packed-by-pointer, boundary catalogue,
the verify gate that makes mismatch inexpressible) + a SPECIFICATION 5.9.1 note;
docs/REPR_PASS_DESIGN.md deleted.

Heap-field packed arrays (Stage 3b) remain BOXED — verified (gate-broaden experiment)
that they crash on the basic construct/push/read lifecycle, not just exotic boundaries;
needs real per-element keep-packed wiring (toString/Json/out-of-shape/filter + the
construct path), a characterized sound boundary, not a one-line flip. 589 + 72 green,
ASan-clean.
- Merge branch 'master' into worktree-agent-a3cbe1e74240cecc0

# Conflicts:
#	crates/lin-codegen/src/codegen/rc.rs
- Merge master into feat/heap-field-arrays (pre-merge sync)
- Merge fix: dot-call empty-literal representation drift (latent UAF) + repr::verify hardening

TWO fixes (heap-field array PACKING is NOT enabled — gate stays scalar-only):

1. Latent memory-safety bug fixed: an empty/inferred array literal as a dot-call
   receiver or argument (`[].fillRecv()`, `x.f([])`) inferred Array(Never) and
   lowered BOXED, but a concrete packed/flat-scalar T[] param's callee does packed
   stride-N push/get → producer/consumer representation drift → garbage stride +
   ptr::copy_nonoverlapping precondition violation (ASan-confirmed on master:
   [].fillArg() into Pt[] gave '1 0 0', want '1 1 4'). infer_call already routed
   array-literal ARGUMENTS through expected-type checking against a concrete param;
   infer_dot_call now does too — for both the literal ARG and the empty RECEIVER
   (checker/call.rs). The Named-alias angle was a red herring; the cause was
   Never-typed empty literals not adopting the resolved param element repr.

2. Soundness gate hardened: repr::verify extended from FieldGet/SealedArrayFieldGet/
   Index to also cover Push (array + element) and sealed IndexSet — so a
   producer/consumer representation mismatch is now a debug-build compile panic,
   not an ASan-only runtime UAF. This is the class that produced the bug above and
   the earlier push/sort UAFs. Unit test verify_catches_push_repr_drift.

Heap-field packed arrays remain BOXED (fail-safe): the map-value round-trip
({String: Neighbor[]} mutated in place AND iterated boxed) is a whole-program
representation conflict, documented in ADR-062 with the re-enable prerequisites
(named full-field runtime descriptor OR cross-module record-taint pass). 592
tests + 72 corpus green, ASan-clean.
- Merge branch 'master' into worktree-agent-a9ef2d323087451da
- Merge branch 'master' into worktree-agent-ac5f8c311f9aa8d01
- Merge master into perf/global-const-fold (pre-merge sync)
- Merge perf/global-const-fold: intern immutable val globals → GlobalOpt const-folds them

Top-level immutable `val` globals now emit with Internal LLVM linkage (was
external), letting GlobalOpt prove single-store-of-constant globals are constant
and fold them — e.g. a `val MOD = …` divisor in a hot loop becomes a magic
multiply-shift instead of a per-iteration idiv. records benchmark ~535ms→~201ms
(~2.66x) = Rust parity; identical RESULT. General: any literal-val constant/
divisor in a hot loop benefits.

Principled + sound: an `immutable: bool` on GlobalValSet/Get threads val(true)/
var(false) from lower.rs; codegen sets Internal iff immutable. A mutable `var`
global stays external (multi-store, NOT folded — genuine shared state). The
var-init-guard flag (single-store of true) is correctly excluded by the gate —
a blanket-internal would have wrongly folded it and skipped initializers. _ir_gv
slots are TU-local (cross-module vals go via a {mod}_{name}__val wrapper fn, not
the global). 598 tests + 72 corpus + ASan green; var-global mutation + cross-fn
val + non-constant val + cross-module all verified correct.
- Merge unboxed-sumtype Stage 0: checker prereqs (type-check only)

Two sound, independently-useful checker fixes (no IR/codegen/runtime change),
the no-risk warm-up for the unboxed sum-type project (design: docs/UNBOXED_SUMTYPE_DESIGN.md):

- Gap 3: infer_index now resolves a Type::Named record alias (with a cycle guard)
  before indexing, so indexing a named-record-typed value works regardless of
  origin (annotation, inferred, mutually-recursive return). Was 'Cannot index
  into type X'.
- Gap 2: match exhaustiveness now credits  arms over a discriminated union
  (distinct-StrLit discriminant) as covering each variant —
  over a union is exhaustive without a redundant else. SOUNDNESS PRESERVED:
  discriminant must be present-on-all + distinct-StrLit (else falls back to exact
  structural check); a supertype/widened arm gets no credit; a missing-variant
  match with no else STILL errors (negative tests prove it).

605 tests + 72 corpus + ASan green. Caught+reverted a fromJson regression
(multi-variant union members are open objects → keep the dynamic-field fallback).
Design doc included. Stage 1+ (the repr/codegen) follow.
- Merge unboxed-sumtype Stage 1: SumNode representation foundation (gated INERT)

The non-recursive scalar sum-type substrate, committed gated-OFF (zero behavior
change, byte-identical corpus): a heap SumNode header mirroring sealed records
([rc|size|desc|u32 tag@16|payload@24]) so lin_rc_retain/IMMORTAL_RC work
unchanged (crates/lin-runtime/src/sumnode.rs, 4 ASan detect_leaks=1 unit tests
green); a Repr::Packed(Layout::SumNode) lattice variant + strict sum_type_eligible
gate (>=2 object variants, shared distinct-StrLit discriminant, all-scalar other
fields — heap/Named/union/recursive → boxed) + oracle/verify SumNode arms; codegen
layout calculus + construct/tag-load/const-offset-field-get/materialize-to-boxed
helpers + release dispatch.

DELIBERATELY INERT: the seed is gated off (sum literals still compile boxed) —
making it live requires the call ABI (pass a sum value by SumNode pointer, read a
sum PARAM as a SumNode) which the agent's own oracle/verify correctly flagged as a
latent UAF when half-wired. Flip points marked NOTE in repr.rs. 605 tests + 72
corpus + ASan green; no new memory behavior. Foundation for Stage 2 (recursive +
the ABI wiring). Design: docs/UNBOXED_SUMTYPE_DESIGN.md.
- Merge branch 'master' into worktree-agent-ae7122bfd79be6a85
- Merge branch 'master' into worktree-examples-consolidation
- Merge branch 'master' into fix/object-get-hang
- Merge fix/object-get-hang: Json/Object value used as typed map { String: T } hangs/corrupts

Json/Object → Map coercion now materializes a real LinMap (tag-dispatched lin_to_map) instead of
reinterpreting a LinObject's bytes as a hash table; defensive find_slot probe bound. Fixes the
std/object.get infinite-loop on an absent key and the heap corruption on a present key when the
receiver is a runtime LinObject (empty {} / Json object field used where { String: T } is expected).
- Merge branch 'master' into worktree-examples-consolidation
- Merge fix/stream-failed-source-error: thread failed-source Error in-band through stream ops
- Merge branch 'master' into worktree-examples-consolidation
- Processes fold (concurrency+result) via lin-engineer agent
- Update guidance
- Merge branch 'master' into worktree-agent-a998bd9184af4ed60
- Update guidance
- Merge branch 'master' into fix/crossmodule-generic-transfer
- Merge fix/crossmodule-generic-transfer: box worker/shared transfer args on static type

Fixes a misaligned-pointer crash when a generic function imported from another module builds an
object-literal message and sends it across a worker boundary — message/request/shared/set were
passing a raw heap pointer through unboxed instead of a boxed TaggedVal. Box on the static type at
all four transfer sites. Unblocks a fully-generic (Json-free) async std/event.
- Merge fix/fmt-generic-type-app: formatter emits generic type application with angle brackets

A generic type application (Bus<T>, Map<K,V>) in a return type / binding annotation was being
formatted as Bus[T] (array syntax), which no longer parses — a meaning-changing formatter bug.
Emit <...> to round-trip.
- Merge branch 'master' into worktree-examples-consolidation
- Merge master into feat/sumtype-live (pre-merge sync)

# Conflicts:
#	crates/lin-codegen/src/codegen/data.rs
- Merge unboxed-sumtype: non-recursive scalar sum types LIVE + sound through all boundaries

A non-recursive scalar sum type (type Shape = Circle{kind:"circle",..} |
Square{kind:"square",..}, distinct-StrLit discriminant, all-scalar other fields)
now packs as an unboxed SumNode end-to-end: construct, match-is dispatch (inline
tag load+switch, NO lin_matches_schema), constant-offset field read, pass-to-fn /
return (SumNode-pointer ABI), and round-trip through Map values + array elements
(materialize-to-boxed on store, project-from-boxed on read). ~2.9x faster than the
boxed-union equivalent on construct+dispatch.

The call ABI was the crux Stage 1 deferred: sum param = SumNode pointer; caller
materializes-to-boxed at Json/union/generic/cross-module/container boundaries;
read-back projects to a fresh SumNode. repr::verify is load-bearing-green with the
seed ON across the whole suite — and was EXTENDED to cover the Coerce/Call-arg/
Return/Map sum boundaries (it now panics at compile time on a boxed value reaching
a SumNode param — the hole that let the map-value bug ship). Map-value-sum +
array-of-sum round-trips fixed (were garbage 6534 / non-exhaustive); a pre-existing
per-read sealed-projection leak in match arms also fixed. ASan-clean (no
per-iteration leak; the fixed 130B is the immortal string-interner, baseline-
identical). 613 tests + 72 corpus green; verify+oracle active.

Foundation for the recursive sum type (Stage 2 — the interp Ast). Design:
docs/UNBOXED_SUMTYPE_DESIGN.md.
- Merge branch 'master' into worktree-examples-consolidation
- Merge branch 'master' into feat/std-event
- Merge branch 'master' into feat/std-event
- Merge branch 'master' into feat/std-event
- Merge branch 'master' into feat/std-event
- Merge fix: pin generic result type-param inside record fields & union index
- Merge fix: async deep-copies captured function-value closures onto worker thread
- Merge master into feat/sumtype-recursive (pre-merge sync)
- Merge fix: mutual-recursion record-return segfault (forward-decl repr mismatch)

Two mutually-recursive functions returning a record segfaulted: when the first
of the pair is checked, a call to the not-yet-checked sibling resolves its return
type from the forward-declared signature, which still carried the UNRESOLVED
Named("R") alias placeholder. unify_types([{v:Int32}, Named("R")]) then formed a
spurious boxed Union as the if-merge/body type — so the function returned a boxed
shape while the sibling actually returned the SEALED PACKED struct; the
return-coerce read the packed-struct pointer as a box (lin_unbox_ptr) → garbage
pointer → SIGSEGV. (Self-recursion escaped it: a direct self tail-call TCOs to a
back-edge, never reading the record cross-frame.)

Fix (checker, infer_call): expand Named aliases in the resolved return type against
the fully-resolved env so a cross-function call's result carries the same
structural sealed shape the callee body produces — every box/coerce/project repr
decision then agrees. Scoped to skip a direct self tail-call (preserves Stage-4
stack-alloc of a TCO-loop accumulator record). Sound: alias expansion yields a
structurally-identical type, only removing the imprecision the repr decisions keyed
on. Repro f(5)→1 ASan-clean; sealed/boxed/String/scalar mutual-recursion + self-rec
(tail and non-tail) all correct; Stage-4 stack opt preserved. 617 tests + 72 corpus
green. Prerequisite for recursive sum types.

(Out of scope, separate pre-existing bug noted: mutual recursion returning an
ARRAY of records corrupts in the sealed-array materialization path.)
- Revert "Merge fix: pin generic result type-param inside record fields & union index"

This reverts commit 6230ecdc2837692db1c29ae6ce4eb20e94c97cb1, reversing
changes made to ae52cd5b278c2406a57a957f4355038bfc7a5ce7.
- Merge branch 'master' into feat/std-event-redo
- Merge feat/std-event: add std/event — fully generic typed event emitters (re-merge)

Restores the std/event module lost when master was hard-reset to origin/master (the earlier merge
cc8dafa was discarded by that reset). Re-merged onto current master and re-verified.

Two layers, generic over the event payload type T (no Json payloads):
  • Layer 1 (async, worker-backed): emitter<T,S> / send<T> / request<T,S> / drain<T,S> / stop
  • Layer 2 (sync, in-process): bus<T> / on<T> / once<T> / off<T> / emit<T> / listenerCount<T>,
    over exported types Listener<T>, Bus<T>, Sub.

Registered in lin-compile and lin-lsp; documented in docs/STDLIB.md and docs-site; example
examples/event-transfers. 619 workspace tests + event/example ASan + fmt-check green.
- Merge fix: erase phantom return-only generic params + pin generic result through record-field index
- Merge branch 'master' into worktree-examples-consolidation
- Merge branch 'master' into worktree-agent-a354bb527d34df5ce
- Merge branch 'master' into worktree-agent-a354bb527d34df5ce
- Merge fix: attribute monomorphized-generic coverage to the generic's source module
- Merge branch 'master' into worktree-examples-consolidation
- **stage3b**: ADR-063 + sealed-record representation verification harness
- Merge branch 'master' into docs/streams-events-tutorials
- Merge docs/streams-events-tutorials: add Streaming I/O and Events tutorials

Two new docs-site tutorials appended after Testing (no renumbering):
  • 13-streams: sources/adapters/terminals, in-band Error threading, write sinks, compression +
    archive adapters, .promise() worker-driven pipelines, single-use semantics.
  • 14-events: the synchronous bus and the async worker-backed emitter, closing with the
    stream-in/process/emit capstone linking back to streams.

nav.json updated; all snippets verified against the compiler; all internal links resolve.
- Merge branch 'master' into stage3b-design
- Merge fix: scalar Float32->Float64 return fpext + flat-array element-width coercion (UInt8[]->Int32[])
- Merge fix: adopt float literal at Float32 context type
- Merge branch 'master' into worktree-examples-consolidation
- Merge branch 'master' into fix/sort-result-leak
- Merge branch 'fix/sort-result-leak'
- Merge branch 'master' into stage3b-design
- Merge branch 'stage3b-design'
- **vscode**: Bundle extension with esbuild into dist/extension.js
- Merge feat: make 'from' a contextual keyword (usable as identifier outside imports)
- Merge branch 'master' into worktree-examples-consolidation
- Merge branch 'master' into worktree-agent-a528e485161129f02
- Merge branch 'master' into worktree-agent-ac70af97e956e35a6
- Merge branch 'master' into worktree-agent-ac70af97e956e35a6
- Merge unboxed-sumtype Stage 2: recursive sum types pack as unboxed SumNodes + tail-return nested-child pushdown fix

Stage 2 of the unboxed tagged sum-type representation (docs/UNBOXED_SUMTYPE_DESIGN.md):
recursive sum types (type Ast = Num | BinOp with recursive left/right) pack
end-to-end as unboxed heap SumNodes (KIND_SUMNODE child slots, recursive RC drop
walk, const-offset child reads, O(1) tag-switch dispatch).

Includes the tail-return correctness fix: a nested sum literal returned from a
function (direct return, if/else tail, match-arm tail) now pushes the expected
variant type into its recursive children so they construct child SumNodes instead
of boxed objects (was: garbage discriminant -> non-exhaustive match). Plus a
recursive-constructor mis-TCO fix and the if/match result-type recursive-child
preservation fix.

Verified: 849 workspace tests, 75 corpus files, fmt --check, and ASan-clean on
build-and-return at N=2000 (zero sumnode leak frames, no UAF/double-free).
- Merge branch 'master' into worktree-examples-consolidation
- Merge fix/macos-net-tcp-flake: fix flaky macOS TCP loopback net test

Two macOS BSD-socket-stack causes: accepted socket inherited the
listener's O_NONBLOCK (fixed in lin_tcp_accept) + handshake-timing
single-accept race (fixed with bounded acceptWithRetry in the test).
All CI legs green on PR #9 incl. macos-latest.
- Merge branch 'master' into worktree-examples-consolidation
- Merge examples consolidation: 16 feature-demo dirs -> 7 real-world projects

Fold the single-feature example demos into larger, idiomatic real-world projects so
examples/ showcases capabilities in context rather than 1:1 per feature:
- streams+wordcount+indexed -> report (lazy Stream CSV, {String:Int32} histogram, std/hash dedup, std/path)
- concurrency+result -> processes (generic Result outcomes, parallel/timeout/retry/threadPool scheduler, std/env)
- codec -> raspberry-controller (TLV telemetry + bit helpers, unified NAL)
- matrix+ffi -> sdl (Vec2/Mat3 physics+rotation; your-own-C FFI at sdl/clib alongside vendored libSDL3.so)
- config+dijkstra -> web-server (startup config load/validate, /route Dijkstra endpoint, std/signal shutdown)

Every consolidated project: idiomatic Lin (no Json in example signatures), >=80% per-file
coverage, tests ported. CI/test rewiring: archive-build + ASan case -> sdl/clib; dropped the
dijkstra argv run; revived the dead SKIP-passing FFI test as a hermetic build; docs swept.
- Merge branch 'master' into worktree-agent-aa64dcb8a8aee2a89
- Merge branch 'master' into worktree-agent-afa6d5e59f73b4d08
- Merge branch 'worktree-agent-afa6d5e59f73b4d08'
- Merge branch 'master' into worktree-agent-aa64dcb8a8aee2a89
- Merge branch 'worktree-agent-aa64dcb8a8aee2a89'
- Merge branch 'master' into fix/tco-loop-exit-leak-b
- Merge commit '1217079'
- Merge commit 'b0965a2'
- Merge branch 'refactor/gate-consolidation'
- Merge branch 'master' into test-consolidation
- Merge branch 'master' into test-consolidation
- Merge branch 'master' into test-consolidation
- Merge branch 'master' into worktree-agent-a97c0adb6180f7b98
- **interp**: Port AST to unboxed recursive sum type (Stage 4 payoff measurement)
- Merge branch 'master' into feat/sumtype-integration
- Merge commit '4ca115b' into feat/sumtype-reland

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge unboxed sum-type Stages 3-4 + keep-packed (re-land onto master)

Re-lands the keep-packed sum-type work that was previously mis-merged onto
feat/iter-combinators instead of master. Stages 0-2 (recursive SumNode AST) were
already on master; this brings the Stage 3-4 + keep-packed delta:

- Keep-packed through boxed containers via TAG_SUMNODE: a SumNode stays packed-by-
  pointer in a record field / {String:_} map value; dynamic consumers (toString/==/
  json/worker-transfer) still materialize. Resolves the store/read repr asymmetry.
- Stage 4: interp.lin AST ported to the sum type. ~0.437s vs 0.526s Json baseline
  (vs 0.768s for the materializing intermediate). RESULT=10460000.
- Soundness fixes: untyped-object store overflow, map round-trip double-release, and
  TCO loop-exit AND back-edge param release dispatched by repr not static type (the
  latter resolving a semantic conflict with master's concurrently-landed
  emit_tco_release_final). ADR-064 + design-doc status.

Verified on current master base: 876 workspace / 652 integration / 65 corpus / fmt
all green; sumtree 12/12 stable; interp + map round-trip ASan-clean.
- Merge branch 'perf/token-alloc'
- Merge branch 'perf/foreach-closure'
- Merge branch 'master' into feat/stage3b-mechanism-i
- Merge branch 'feat/stage3b-mechanism-i'
- Merge branch 'master' into feat/stage3b-widen-string
- Merge branch 'feat/stage3b-widen-string'
- Merge branch 'fix/sealed-json-view-leak'
- Merge branch 'master' into perf/capturing-closure-inline
- Merge perf/capturing-closure-inline: inline capturing closures at literal .for/combinator sites

Relax the capture-less inliner (inlinable_lambda) to inline a LITERAL capturing lambda
at array .for / range().for / map / filter / reduce call sites, eliminating the boxed
per-element closure-call ABI (box arg + indirect call + release + free-shell).

- Captures resolve by the same outer_slot in the enclosing builder (no env struct);
  ADR-012 shared-var-cell + global-var mutation preserved automatically. Guarded by
  capture_resolvable + repr-match; bails to the boxed path otherwise.
- Latch-relative back-edge/phi wiring so a body that emits its own blocks (inner
  .filter/match/if) doesn't malform the loop CFG (the spike's hang bug).
- Array .for element-box fully released (no leak/double-free).

Measured: ~2x on a closure-ABI-bound microbench (range(0,2e8).for, 6.1s->2.9s).
RAPTOR modest (GROUP -2.4%, RANGE -4.6%) — its hot loops are body-bound (Json field
access), digest BYTE-IDENTICAL (group=26203913 range=773022892 journeys=139).

Verified: 912 workspace / 670 integration / 65 corpus green; 10 new closure tests incl.
block-emitting-body (filter+match), global-var, stream-unchanged, non-literal-unchanged;
ASan zero new leaks; RAPTOR digest verified on full GTFS feed.
- Merge branch 'fix/push-into-json-field'
- Merge branch 'fix/sealed-field-get-out-of-shape'
- Merge branch 'fix/for-sealed-string-elem-leak'
- Merge branch 'feat/widen-string-3'
- Merge branch 'feat/widen-scalar-array'
- WIP checkpoint: gather all 12 new modules + 5 enrichments (pre-consolidation, pre-wiring)
- Consolidate hash->encoding, url->http, os->process, result->object (content+deletes)
- Wire+merge compiler-wiring, relocate url/os/result tests, add bignum/decimal tests (bignum/decimal blocked on foreign scalar-union compiler bug)
- Consolidate modules + JSDoc comment pass + supporting compiler fixes
- Preserve blank line between leading comments; use it to separate module headers from first-decl docs
- Also preserve a blank between the last leading comment and its declaration
- Merge branch 'master' into integrate/stdlib-consolidation
- Merge branch 'master' into feat/widen-nested-record
- Merge branch 'feat/widen-nested-record'
- Merge branch 'fix/nested-string-record-array-iter'
- Merge branch 'master' into fix/repr-nested-sealed-array-field
- Merge branch 'fix/repr-nested-sealed-array-field'
- Merge branch 'master' into feat/sealed-kind-map
- Merge branch 'master' into feat/sealed-kind-map
- Merge branch 'feat/sealed-kind-map'
- Merge branch 'fix/narrow-sealed-gate-scalar'
- Merge branch 'master' into worktree-agent-a811f2de4ce3fd79d
- Proposals
- More paths
- Merge branch 'master' into fix/union-tailcall-uaf
- Merge fix/union-tailcall-uaf: RC-soundness for concrete values crossing the union boundary
- Merge fix/raptor-keys-null-narrow: && flow-narrowing + clean type Display; unbreak RAPTOR
- Merge master into fix/sealed-array-map-repr
- Merge fix/sealed-array-map-repr: coerce boxed combinator-result bound to packed sealed-array annotation (fixes silent data corruption)
- Objective C: fix inline range-for element-box leak (scalar->union)

range(0,N).for(n => ... dynamic-op(n) ...) bound the i32 counter to a Json/union
param via coerce_arg_to_param_repr, which emits lin_box_int32 (a fresh +1 TaggedVal
shell for values outside the small-int cache). The inline path deliberately did not
register the param bind owned, so the shell leaked ~16B/iter (303634B at N=20000).
Fix: inline_lambda_body_tracking_elem_boxes returns the scalar->union element boxes;
lower_range_for frees each shell via FreeBoxShellIfDistinct after the body (mirroring
the non-inline elem_boxes path). Shell-only + cached-box-safe. Leak 303634B->18B
(constant residual), no UAF/double-free across N=200/2k/20k + push-transfer attack;
suite 683 green; RAPTOR digest byte-identical.
- Objective C (extend): reclaim scalar->union param-bind box in ALL inline combinators

inline_lambda_body now frees each tracked scalar->union param-bind box shell
(FreeBoxShellIfDistinct vs the body result) so the inline for/map/filter/reduce/while
paths over a flat-scalar element with a Json/union lambda param no longer leak the
per-iteration box. Shell-only + cached-box-safe + result-distinct guarded.
ASan-clean (constant residual, no UAF/double-free) on for/map/filter/reduce/range-for
+ push-transfer; suite 683 green.
- Merge fix/inline-for-elembox-leak: reclaim scalar->union element-box shell in inline range-for/combinators (fixes ~16B/iter leak)
- Merge docs/perf-retrospective-dict-vs-record: dict-vs-record de-Json finding into path-n proposals
- Allow type aliases resolving to String as map keys
- **ir**: Path-6 6a combinator-chain fusion (reduce+for terminals)
- **ir**: 6b specialized dispatch — redirect concrete-typed std/array length/push to intrinsic (skip Json box)
- Merge branch 'master' into perf/integrate-inplace-fusion
- Merge perf/integrate-inplace-fusion: in-place packed combinators + chain fusion + length dispatch

Integrates two complementary, separately-verified performance wins (no userland change,
benchmark .lin unchanged — the RAPTOR full-typing regression is deliberately excluded):

- IN-PLACE packed combinators (from path1-packed-records): single-combinator reduce/map/
  for/length over a packed sealed-record array read elements by const-offset pointer with
  NO per-element materialize (~34-55x on a lone packed reduce). + Step-3 String-field read
  capability (gate stays scalar+Bool). + the Trip|Null tail-call UAF fix + a per-iteration
  index/element box-leak fix (both real RC-soundness fixes).
- COMBINATOR-CHAIN FUSION (path-6 6a): map().filter().reduce() chains fuse into ONE loop,
  no intermediate arrays, no per-stage closure call (~2.8x on the cross-lang pipeline
  workload — Lin now beats Rust/Go there; ~3.4x on tight chains).
- LENGTH dispatch (path-6 6b): concrete-receiver length()/push() redirect to the direct
  intrinsic, skipping the Json box (~1.35-1.8x on length-bound loops).

The two combinator paths coexist (disjoint by shape: single packed op -> in-place; chain
-> fused). Verified: 1026 workspace / 687 integration tests pass; lin fmt + 72/72 corpus;
ASan detect_leaks=0 AND =1-with-scaling clean on all packed/fused shapes (non-scaling
interner residual only); cross-lang correctness gate passes all 7 workloads; RAPTOR digest
byte-identical (group=26203913 range=773022892 journeys=139); cross-lang regression sweep
shows no regression (pipeline 75ms->27ms, all others flat within noise).
- Update docs
- Merge commit '6e32b624' into feat/promise-type
- Merge master (Promise<T>) into feat/shared-generic
- Merge branch 'master' into feat/array-callback-keys
- Merge feat/array-callback-keys: generic key type K for sortBy/searchBy/dedupBy
- Remove extra file
- Merge branch 'master' into perf/csv-clone-unique
- Merge branch 'master' into perf/object-eq-index
- Agent 3 findings
- **runtime**: Positional fast path for lin_object_eq + A/B harness
- Merge branch 'worktree-proposals-path10-14'
- Fix tagged-array write sinks corrupting packed sealed buffers
- RAPTOR port performance fixes (7 commits, ~23% total)
- Clean up
- Fix parenthesized function type in return position
- Fix if-merge over an opaque/Json function-call result
- Fix raspberry-controller udpBind Int32|Error type error (CI example-run blocker)
- Link-error details no longer truncated to only ld warnings
- MacOS CoreFoundation/IOKit link fix + name symbols in link-error details (PR #12)
- Merge 9C seal-propagation: fix silent corruption in nested sealed-record-array reads

A typed nested sealed-record-array read (outer[0]["items"][0]["a"]) returned
garbage on master (printed '7 0' instead of '33 44'): the producer object
literal fell to undirected inference and built a boxed array while the consumer
read it as sealed/packed. The producer now seals to match the consumer's
annotation. Gate stays scalar+Bool (checker-only, not a packing widen).

Verified: 7 0 -> 33 44, 701 integration tests, RAPTOR digest byte-identical,
gate unchanged, ASan clean. One of three salvaged wins from the Path-9 effort
(heap-field packing itself retired CLOSED-NEGATIVE).
- Merge Step 8.1: record-combinator chain fusion (~2.07x)

Widens the merged Tier-2 combinator fusion to sealed-RECORD element arrays and
array-producing terminals: recs.filter().map().reduce() over a record array
becomes a single const-offset pass, no per-stage intermediate array. Includes
two pre-existing leak/UAF fixes in the multi-stage fuser (reclaim
map-produced/source values).

Verified: 2.07x measured (2M-record chain, median-7, identical output),
705 integration + 72/72 lin tests, ASan leak-constant (no per-element scaling).
lin-ir/src/lower.rs only. Second of three salvaged Path-9 wins.
- Merge dict->Map fidelity: type RouteScanner.routeScanPosition as { String: Int32 }

Routes 783k dict reads to lin_map_get on the RAPTOR bench (fidelity/correct
typing, not a measured speedup). Re-derived on top of master's ~23% RAPTOR perf
rewrite (which had deleted the original code path). RAPTOR .lin only.

Verified: RAPTOR 9/9, digest byte-identical group=26203913 range=773022892
journeys=139. Third of three salvaged Path-9 wins.
- Merge fix/tco-leak-rebased: release TCO param-slot for heap-bearing sealed records

Genuine master-reachable scaling leak (verified by IR on master, NOT a packing-chain
artifact): a standalone heap-bearing sealed record (e.g. Trip{id:String, stops:ST[]} —
seals on master regardless of the scalar+Bool array-element gate) threaded through a
self-tail-recursive param slot had 0 sealed_release in the loop — the old slot value was
overwritten by the back-edge store with no release, leaking ~32-328 B/iter scaling.

Fix narrows tco_param_needs_release's sealed-record carve-out to PURELY-scalar records
(sealed_record_is_heap_bearing); heap-bearing sealed records now participate in TCO
param release. IR: 2 sealed_release in loop() (was 0). Regression test added; the
Trip|Null TCO UAF soundness guard still passes; full cargo test --workspace 0-fail.
- Retry relocated-binary exec on ETXTBSY in FFI rpath test (fixes parallel-suite flake)
- **codegen**: Drop dead is_heap arms from sealed_array_elem_materializer
- Revert "perf(ir): admit capturing literal lambdas at Layer-1 combinator-inline gate"

This reverts commit 4ebfd90f290cbbf7dac8984c85d82827010526e8.
- **raptor**: Fully type trips (Trip[] loader + typed Conn tuple)
- Language
- Merge branch 'master' into feat/null-coalescing

# Conflicts:
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Add hashmap
- **ir**: Complete ownership_verify intrinsic table — async/worker/Shared/Stream/FromJson families + 3 UNSURE upgrades
- Merge branch 'master' into feat/tar-entries
- **raptor**: Clean-map re-port of lin-typed — kill Json (132→~3), val-not-var, ?? / optional-chaining, keep memory-efficient map repr
- Merge branch 'master' into feat/tar-entries

DECISIONS.md conflict: master claimed ADR-067 for heap-field SumNodes;
the TarEntry ADR is renumbered to ADR-068 (spec cross-ref updated).
- Merge feat/tar-entries: composable tar streaming (entries/header/body, ADR-068)
- Merge feat/tar-loader-typed: tar.gz streaming loader for the typed RAPTOR port
- **raptor**: Rounds-as-array in lin-typed — delete sortedRoundKeys/roundKeys.lin
- Stage-0 scan sentinel + baselines + probe-corrected decisions
- Merge master (branch-policy doc) into reset/main
- Merge Stage-1 D3a: anon-structural param monomorphisation (+ inner-fn rename fix)
- Merge master (generic inner-fn collision fix) into reset/main

Semantic conflict resolved in the same commit: both lanes independently added
rename_inner_fns (D3a fix-round for the anon axis; master fix for the
generic+callback axes). Kept one definition + a NOTE that every spec axis must
call it. Verified on the unified tree: 766/0 integration, 72/72, genclo +
worker-transfer + D3a matrix + leg-1 dyncheck repros all correct, sentinel exact.
- Merge master (total literal-key index) into reset/main
- Merge fix/var-capture-loop-leak: free per-iteration var-cells in inline loop bodies
- Merge master (var-capture leak fix + doc status) into reset/main
- Merge branch 'master' into feat/literal-union-keyed-record
- Merge escaping-var crash-family regression tests (both verified working)
- Merge branch 'master' into feat/indexset-returns-value
- Merge branch 'master' into reset/main

# Conflicts:
#	crates/lin-ir/src/lower.rs
- Clean up CLAUDE.md
- Merge branch 'feat/number-limit-consts'

Add integer-limit constants to std/number; fix i64::MIN lexer panic and
big-unsigned-decimal formatter flattening.
- Merge branch 'master' into reset/main
- Merge branch 'master' into feat/std-datetime
- Merge branch 'master' into feat/std-datetime

# Conflicts:
#	stdlib/number.test.lin
- Merge branch 'feat/std-datetime'
- Merge branch 'feat/datetime-offset'
- Lin engineer update
- Claude guidance
- Error messages
- Merge branch 'master' into fix/linmap-indexmap
- Manual raptor port
- Merge branch 'master' into fix/coalesce-default-infer
- Merge branch 'master' into fix/nested-match-undefined-temp
- Merge branch 'master' into fix/linmap-indexmap
- Update lin engineer
- Merge branch 'master' into reset/linobj-del-p3
- Clean up
- WIP Raptor port
- Merge branch 'master' into reset/linobj-del-p45
- Merge branch 'lane/a2-sealed' into integ/wave-a
- Merge branch 'lane/a3-boxing' into integ/wave-a
- Merge branch 'lane/a6-string' into integ/wave-a
- Merge branch 'lane/a5-rc-uaf' into integ/wave-a
- Merge branch 'lane/j2-docs'
- Merge branch 'lane/j3-docssite'
- Merge branch 'master' into lane/a4-rcelide
- Merge branch 'lane/a4-rcelide'
- Merge branch 'lane/b5-data-split' into integ/wave-b-safe
- Merge branch 'master' into lane/b7-infer-if
- Merge branch 'lane/b7-infer-if' into integ/wave-b-safe
- Merge branch 'master' into lane/b1-gate
- Merge branch 'lane/b1-gate' into integ/wave-b-safe
- Merge branch 'master' into lane/b8-rcty
- Merge branch 'master' into lane/b3-nkind
- Merge branch 'master' into lane/b4-lower
- Merge branch 'master' into lane/r0-cache
- Merge branch 'master' into lane/r0-float32
- Update lock
- Merge remote-tracking branch 'origin/master' into fix/lsp-imported-type-resolution
- Merge pull request #13 from Lin-Language/fix/lsp-imported-type-resolution

fix(lsp): resolve imported type aliases in annotations
- Merge remote-tracking branch 'origin/master'

# Conflicts:
#	crates/lin-codegen/src/codegen/data.rs
- Merge pull request #14 from Lin-Language/fix/macos-sealed-desc-alignment

fix(codegen): 8-byte-align nested pointers in sealed named descriptors (macOS ld64)
- Merge branch 'master' into lane/0xfe-inline-p1
- Merge branch 'master' into lane/0xfe-phase2
- Merge branch 'master' into lane/0xfe-phase2
- Merge branch 'master' into lane/interp-borrow-rc
- Merge branch 'master' into lane/map-value-unbox
- Merge branch 'master' into lane/seal-union-ptr
- Merge branch 'master' into lane/seal-union-ptr
- Merge branch 'master' into feat/enable-smi
- Merge branch 'master' into investigate/interp-leak
- WIP lin raptor port
- **columnar**: Struct-of-arrays record array design + runtime spike
- Merge branch 'master' into explore/columnar
- Merge branch 'master' into feat/lsp-organize-imports
- Ssh mapping
- Raptor WIP
- Update gitignore
- Update Lin Engineer
- Add extension to devcontainer
- Merge branch 'master' into feat/function-overloading
- Merge branch 'master' into worktree-agent-ae83413569c383e27
- Preserve named record type alias in Type::Object for Display/LSP
- Lin test UX — suite CodeLens, grouped Testing tree, runSuite, result surfacing
- WIP raptor port
- Merge branch 'master' into fix/nested-int-keyed-map-value-lookup
- Merge branch 'master' into fix/sealed-nkind-uint-misalignment

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge commit 'ef9ec3f4' into fix/resolve-type-span-diagnostic

# Conflicts:
#	crates/lin-check/src/resolve.rs
- Clearer diagnostics for bare-key record types (leaf-accurate span + quoting hints)
- Merge master into fix/sealed-union-materialize-nkind

Conflict resolution:
- tags.rs: master added NKIND_UINT32/16/8 (12-14); branch added NKIND_INT16/8 (15-16).
  Removed duplicate constant block; kept both in nkind_size_align.
- types.rs: master mapped Int8/Int16 → NKIND_INT32; branch gave them NKIND_INT8/16.
  Kept branch's finer-grained mapping (correct slot-width encoding).
- sealed.rs: auto-merge duplicated NKIND_UINT32/16/8 arms in 3 match blocks.
  Removed master's duplicates; kept branch's (use u64 not i64 cast for unsigned).
- map.rs: both sides added null guard to lin_map_set_int. Kept branch comment.
- index.rs: single conflict in compile_ir_index_set Union branch; kept master's
  cleaner implementation (functionally equivalent to branch's).
- Merge branch 'master' into feat/mismatch-drilldown
- Merge branch 'master' into worktree-agent-ab560c69ca6b615aa

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-a008cd062ba733611

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-ac764fb135f94b98c

# Conflicts:
#	crates/lin-check/src/checker/function.rs
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge remote-tracking branch 'origin/master'

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-a653d7d7c381406fb
- Merge branch 'master' into worktree-agent-a653d7d7c381406fb
- WIP raptor port
- Update docs
- Merge branch 'worktree-agent-a9b0880287112c0c3'

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into fix/seed-cyclic-type-aliases

# Conflicts:
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-a788c047a04ba08ef

# Conflicts:
#	crates/lin-check/src/checker/mod.rs
#	crates/lin/tests/integration.rs
#	docs/DECISIONS.md
- Merge branch 'master' into worktree-agent-a983bee0e6fe846d3

# Conflicts:
#	docs/DECISIONS.md
- WIP raptor port
- Merge branch 'master' into worktree-agent-a268cf1f639ab6a92
- Merge branch 'master' into worktree-agent-acec1e10e684d729a
- Merge branch 'master' into worktree-agent-a1323dad4c9fba251
- Merge branch 'master' into worktree-agent-a2c4f19e45d445805
- Merge branch 'master' into worktree-agent-af1a6b7ef88a98c32

# Conflicts:
#	crates/lin/tests/integration.rs
- Merge branch 'master' into feat/utility-types

# Conflicts:
#	crates/lin/tests/integration.rs
- WIP raptor port
- Fixes for raptor port
- Merge branch 'master' into bedrock-arrspread
- Merge branch 'master' into bedrock-arrspread
- Finish raptor port
- Merge branch 'master' into bedrock-pack
- Revert "fix(codegen): keep sealed-record arrays packed when boxed into a union slot"

This reverts commit eab8e3ac0413f9d5f173d30e4782d9c4c05f117c.
- Add freeze note
- Merge branch 'master' into bedrock-keeppack2

### Performance

- Performance improvements
- Performance improvements in stdlib
- Use lin_object_values/lin_object_entries intrinsics for single-pass values/entries
- **lin-runtime**: Cache small-int and bool boxes (CPython-style interning)
- **stdlib**: Range() uses the lin_range builtin instead of 4 closures
- **lin-runtime**: Widen small-int box cache to [-128, 1024)
- **codegen**: Mark user/closure functions nounwind
- **codegen**: Re-apply nounwind attrs after codegen-split refactor
- **runtime**: Intern string literals (immortal cache)
- **object**: Faster object-literal construction (~10% on object_access)
- **stdlib**: Append/prepend/groupBy runtime intrinsics (TODO #597, #600)
- **array**: Route map/filter/reduce through flat lin_* intrinsics with representation-safe reads (ADR-068)
- **array**: Zero-per-element-box map/filter/reduce pipeline (~10x at -O2, ADR-069)
- **lin-ir**: Borrow the container base of an Index/IndexSet (RC elision)
- **codegen**: Inline flat scalar-array reads instead of calling the runtime accessor
- **codegen**: Fold flat-array bounds check to a single unsigned compare
- **runtime**: Single-allocation LinObject — header + entries in one block
- **codegen**: Drop dead string_release on immortal interned object keys
- **codegen**: Inline scalar-only object literal construction
- **codegen**: Inline object construction for RC-typed fields (Phase 2)
- **stdlib**: Add O(1) byteAt string primitive (fixes O(n^2) Lin-side scanning)
- **codegen**: Inline lin_string_byte_at (O(1) byte accessor) — +20%
- **codegen**: Inline flat-scalar array PUSH and SET hot paths
- **ir**: Cheap StrLit discriminator for closed-concrete-union `is V`
- **runtime**: Lazy O(1) hash side-index for large Json objects (RAPTOR #4b)
- **raptor**: Type createRaptor index maps as { String: T } (O(1)); fix nested-map codegen
- **raptor**: Type ScanResults bestArrivals/kArrivals as { String: Int64 } maps
- **sort**: Inline unboxed scalar merge sort for capture-less literal comparators
- **link**: --gc-sections / -dead_strip to drop unreferenced runtime in link
- **test**: Compile test files in parallel
- **codegen**: Intern immutable top-level val globals so GlobalOpt folds them
- **ir,codegen**: Fuse arr[i].field over boxed Object[] of sealed record (BoxedArrayFieldGet)
- **ir**: Fuse range(a,b).for(f) into a counted loop
- **lin-ir**: Inline capturing closures at literal .for/combinator call sites
- **std/csv**: Fix O(n²) parse — use short-circuiting while, not range().for
- Perf
- **ir**: Path-1 Step 1+2 — in-place packed-array for/length, no materialize
- **ir**: Path-1 Step 1+2 — in-place packed map/reduce field reads
- **ir**: Path-1 Step 3 — in-place String field read capability; gate stays scalar+Bool (oracle blocker)
- **ir**: Eta-expand bare-fn combinator callbacks for inline+direct dispatch
- **ir**: Inline-dispatch .for() by routing it through the lin_for intrinsic
- **ir**: Inline-dispatch .while() via an inline lower_while loop + lin_while routing
- Perf update
- **runtime**: O(1) hash-index inner lookup in lin_object_eq for large objects
- Drop per-row CSV header clone and per-element double-probe in unique
- **runtime**: Positional fast path in lin_object_eq (same-shape compare, zero-alloc)
- **raptor-bench**: Cache time parsing in the GTFS loader (mirrors node TimeParser)
- **raptor-bench**: Compute round keys once per round, not per access
- **raptor-bench**: Hoist runsOn key strings to once per scan/pre-filter
- **raptor-bench**: Hoist scanBack loop invariants out of the backward scan
- **raptor-bench**: Replace sameTrip with the boolean it computes
- **raptor-bench**: Resolve loader column indices once per file
- **raptor-bench**: Early-exit overtakes check, hoist interchange, defer previousArrival, single transfers read
- **ir**: Step 8.1 — widen combinator fusion to sealed-record sources + array-producing terminals
- **raptor**: Type RouteScanner.routeScanPosition as { String: Int32 } map
- **stdlib**: Object.pick bind-once (review #6)
- **stdlib**: BuildQuery uses string.join not O(n^2) joinAmp (review #3)
- **stdlib**: Array.chunk inner copy via slice not boxed push loop (review #7)
- **stdlib**: Csv scanners tail-recursive, not range().while (review #1)
- **stdlib**: Csv trimAsciiWs tail-recursive, not range().while (review #2)
- **runtime**: Decode union probe via save-len/truncate, not path.clone (#5)
- **runtime**: Decode array-index path via write!, not format! (#3)
- **runtime**: Float-to-string via stack buffer / direct write!, not format! (#9)
- **runtime**: Display stringifier appends into one buffer, not Vec+format!+join (#6)
- **runtime**: Decode object fields via byte-key lin_object_get_bytes, no temp LinString (#4)
- **runtime**: Flat-scalar get_tagged routes ints through the box cache (#2)
- **ir**: Admit capturing literal lambdas at Layer-1 combinator-inline gate
- **runtime**: ToString small-int cache — immortal LinString per [-128,1024) int
- **runtime**: Utf8Bytes via one-memcpy lin_string_utf8_bytes intrinsic (#11)
- **runtime**: FromCodePoints via one-pass lin_string_from_code_points intrinsic (#4)
- **runtime**: Single-pass tryParseInt32/Float64 via lin_try_parse_* intrinsics (#10)
- **ir**: Fuse flatMap as a push-model loop-nest stage
- **ir**: Recognize monomorphized flatMap spec + fuse empty-inner
- **ir**: Read narrowed sum-variant scalar/child field directly off SumNode
- **ir**: Re-land capturing-lambda combinator inline + fix loop-body alloca stack overflow
- **ir**: Wave C commit 1 — callback-identity spec axis for find/some/every
- **ir**: Wave C commit 2 — substitute callback param with L (devirt)
- **ir**: Wave C commit 3 — regression test + WAVEC.md
- **ir**: Complete Wave D flatMap fusion (string-inner, lone, barrier-split)
- **repr**: Admit heap-field variants to discriminated SumNodes — const-offset reads, no materialization
- **raptor-typed**: De-materialize hot scan + PREP per-stop reads
- **runtime**: Hash-filter probe in lin_map_get — skip key_eq on hash mismatch
- **runtime**: Fix map profiling init order + use AtomicU8 state machine
- **ir**: Elim intermediate LinObject when object literal flows into sealed record param
- **codegen**: Sealed_project_from — per-tag force+direct-getter, no whole-source copy
- **runtime**: Small-string freelist + int-key serialization fix
- **rc-elide**: Replace bounded BFS with post-dominator chain walk
- **runtime**: Widen small-int cache from [-128,1024) to [-128,65536)
- **map**: INITIAL_CAP 8→4 — small maps alloc 4 slots not 8 (-1.4GB RAPTOR RSS, digest exact, byte-identical IR)
- **map**: Value-unbox LinMap slots — homogeneous maps store 8B payload not 16B TaggedVal
- **rc-elide**: Convention-aware elision across Borrow calls and intrinsics
- **map**: Birth materialized record-maps MIXED to eliminate value-unbox churn
- **smi**: Enable SMI integer boxing under the smi feature flag
- **check**: Seal single-pointer union fields in records (interp Cursor fix)
- **stdlib**: Replace some/every/find lin_while impl with lin_some/lin_every/lin_find intrinsics — PREP 41s→10s

### Refactor

- **stdlib**: Use dot-application style throughout
- **lower**: Centralize container-insert RC rule into transfer_into_container
- **codegen**: Split codegen.rs into a module tree (ARCH cleanup Phase 2)
- **codegen**: Extract rt_* runtime decls into RuntimeFns struct (ARCH cleanup Phase 4)
- **codegen**: Builder façade trait removes build_*().unwrap() noise (ARCH cleanup Phase 3)
- **check,parse**: Split checker.rs & parser.rs into module trees (ARCH cleanup Phase 5)
- **stdlib**: Use index-assign/.for sugar instead of Rust FFI
- **codegen**: Remove four unused closure-wrapper forwarders
- **template**: Rename .lint template files to .jinja
- **stdlib**: Move iterable combinators to std/iter (mechanical relocation)
- **fmt**: Single comment-preserving format_source shared by CLI + LSP; drop duplicate VSCode formatter
- **ir**: Extract shared carry-class machinery into carry.rs (Stage 1)
- **stdlib/event**: Use std/object.get now that the Json/Object→Map coercion is fixed
- **stdlib/event**: Make std/event fully generic — no Json payloads
- **repr**: Consolidate the Stage-3b packability gate to one source of truth
- **std/crypto**: Compose hex/UTF-8 plumbing in Lin over std/encoding, drop 9 redundant intrinsics
- **repr**: Delete never-emitted Path-9 keep-packed IR machinery
- **lower**: Unify index/packed loop emitters behind emit_combinator_loop
- **lower**: Re-express lower_while via emit_combinator_loop
- **lin-ir**: Consume ownership fact for Index result lifetime
- **lin-ir**: Consume ownership fact for owning-read/store strategy
- **lin-ir**: Consume ownership fact for borrowed-container-base gate
- **ir**: Migrate record_escape_alias gate into ownership_verify::escape_alias_convention
- **ir**: Migrate transfer_into_container fresh-vs-retain decision into ownership_verify::container_insert_convention
- **ir**: Migrate box-shell reclaim (made_fresh_box) decision into ownership_verify::box_shell_reclaim
- **ir**: Migrate bound-box inner-+1-move (made_fresh_box) decision into ownership_verify::bound_box_moves_inner
- **ir**: Route inline owning-read trichotomies (FieldGet + boxed-array field) through own_for_read → ownership_verify::owning_strategy
- **raptor-typed**: Replace intOr helper with ?? coalesce
- **codegen,check**: Delete compiler-confirmed dead code (Group 1)
- **ir,check,codegen**: Delete 3 more dead-code items (Group 2)
- **check**: Rename is_json/is_json_dynamic → is_any_val post ADR-069 rename
- **check**: Rename json_type() → any_val_type() post ADR-069 rename
- **codegen**: Split data.rs into data/{array,object,index,coerce}.rs
- **check**: Extract join_branch_types from infer_if merge logic
- **check**: Hoist packed-vs-boxed gate predicates to Type canonical methods
- **ir**: Hoist is_concrete_rc_ty to ir.rs, delete rc_elide/ownership_verify copies
- **ir**: Split lower.rs god-file into lower/ module tree
- **tags**: Single-source nkind→size table in lin-common, eliminate dual derivations
- **codegen**: 5 strictly behaviour-preserving cleanup tasks
- **check**: Replace bespoke Type::TarEntry with generic Type::Opaque(name)
- **stdlib/csv**: Type leaf scanner returns as records instead of AnyVal
- **stdlib**: Fold rangeStep into a 3-arg range overload
- **stdlib/csv**: Drop stale AnyVal/recursion workarounds; the 3 bugs are fixed
- **stdlib/csv**: Type the stringify path; csv.lin is now AnyVal-free
- **check**: Extract shared capture-recording loop (dedup dot-call fix)
- **codegen**: Remove dead sealed_array_project_from (orphaned by bug#2 fix)
- **check**: Desugar dot-calls to prefix calls, collapse mirrored resolution (Cluster 3)
