# std/number

std/number — numeric parsing, conversion, and fixed-width casts.

Two parsing styles: the bare `parseInt32`/`parseFloat64` raise a runtime error on bad input, while
`tryParseInt32`/`tryParseFloat64` narrow to `null` instead so callers can test with a plain
`== null` / `is Int32`. Guard untrusted input with `isInt32`/`isFloat64`, or just use the
try-variants. `toInt32`/`toFloat64`/`toFloat32` convert between the numeric types (truncating or
widening). The fixed-width casts (toUInt8/toInt8/…/toUInt64) truncate/reinterpret to the target
width — the building blocks for the bit-level packing in std/bytes. Each is an OVERLOAD PAIR
(ADR-074/075): a `UInt64` overload for an already-unsigned source, and an `Int64` overload so a
value computed in `Int64` can be narrowed into a small field (it cannot reach the UInt64 overload,
because `Int64 -> UInt64` is not an implicit coercion — it could wrap a negative).

```lin
import { parseInt32, parseFloat64, toInt32, toFloat64, isInt32, isFloat64 } from "std/number"
```

## Reference

#### `MAX_UINT8`

```lin
val MAX_UINT8: UInt8
```

Largest `UInt8` value (255).

#### `MIN_INT8`

```lin
val MIN_INT8: Int8
```

Smallest `Int8` value (-128).

#### `MAX_INT8`

```lin
val MAX_INT8: Int8
```

Largest `Int8` value (127).

#### `MAX_UINT16`

```lin
val MAX_UINT16: UInt16
```

Largest `UInt16` value (65535).

#### `MIN_INT16`

```lin
val MIN_INT16: Int16
```

Smallest `Int16` value (-32768).

#### `MAX_INT16`

```lin
val MAX_INT16: Int16
```

Largest `Int16` value (32767).

#### `MAX_UINT32`

```lin
val MAX_UINT32: UInt32
```

Largest `UInt32` value (4294967295).

#### `MIN_INT32`

```lin
val MIN_INT32: Int32
```

Smallest `Int32` value (-2147483648).

#### `MAX_INT32`

```lin
val MAX_INT32: Int32
```

Largest `Int32` value (2147483647).

#### `MAX_UINT64`

```lin
val MAX_UINT64: UInt64
```

Largest `UInt64` value (18446744073709551615).

#### `MIN_INT64`

```lin
val MIN_INT64: Int64
```

Smallest `Int64` value (-9223372036854775808).

#### `MAX_INT64`

```lin
val MAX_INT64: Int64
```

Largest `Int64` value (9223372036854775807).

#### `parseInt32`

```lin
val parseInt32 = (s: String): Int32
```

Parse `s` as a base-10 Int32.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of Int32 range — use
  `tryParseInt32` for safe parsing.

**Example:**

```lin
parseInt32("42")   // 42
```

#### `parseInt64`

```lin
val parseInt64 = (s: String): Int64
```

Parse `s` as a base-10 Int64.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of Int64 range.

**Example:**

```lin
parseInt64("9000000000")   // 9000000000
```

#### `parseUInt8`

```lin
val parseUInt8 = (s: String): UInt8
```

Parse `s` as a base-10 UInt8.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of UInt8 range.

**Example:**

```lin
parseUInt8("255")   // 255
```

#### `parseUInt16`

```lin
val parseUInt16 = (s: String): UInt16
```

Parse `s` as a base-10 UInt16.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of UInt16 range.

**Example:**

```lin
parseUInt16("65535")   // 65535
```

#### `parseUInt32`

```lin
val parseUInt32 = (s: String): UInt32
```

Parse `s` as a base-10 UInt32.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of UInt32 range.

**Example:**

```lin
parseUInt32("4000000000")   // 4000000000
```

#### `parseUInt64`

```lin
val parseUInt64 = (s: String): UInt64
```

Parse `s` as a base-10 UInt64.
- **`s`** — the string to parse.
- **Returns** the parsed integer. Runtime error if unparseable or out of UInt64 range.

**Example:**

```lin
parseUInt64("18446744073709551615")   // 18446744073709551615
```

#### `parseFloat32`

```lin
val parseFloat32 = (s: String): Float32
```

Parse `s` as a Float32.
- **`s`** — the string to parse.
- **Returns** the parsed floating-point value.

**Example:**

```lin
parseFloat32("3.14")   // 3.14
```

#### `parseFloat64`

```lin
val parseFloat64 = (s: String): Float64
```

Parse `s` as a Float64.
- **`s`** — the string to parse.
- **Returns** the parsed floating-point value.

**Example:**

```lin
parseFloat64("1e10")   // 10000000000.0
```

#### `toInt32`

```lin
val toInt32 = (v: Float64): Int32
```

Convert a Float64 to an Int32 by truncation toward zero.
- **`v`** — the float to convert.
- **Returns** the truncated Int32. Runtime error if `v` cannot be represented as an Int32.

**Example:**

```lin
toInt32(3.9)   // 3
```

#### `toInt32`

```lin
val toInt32 = (v: Int64): Int32
```

Truncate a signed `Int64` to an Int32 (low 32 bits, two's-complement) — the integer→Int32 cast
the `Float64` overload above does not cover (ADR-074/075 overload of `toInt32`).

**Example:**

```lin
toInt32(5000000000)   // 705032704  (low 32 bits)
```

#### `toFloat64`

```lin
val toFloat64 = (v: Int32): Float64
```

Widen an Int32 to a Float64.
- **`v`** — the integer to convert.
- **Returns** the equivalent Float64 (always exact).

**Example:**

```lin
toFloat64(42)   // 42.0
```

#### `toFloat32`

```lin
val toFloat32 = (v: Float64): Float32
```

Narrow a Float64 to a Float32.
- **`v`** — the double to convert.
- **Returns** the value rounded to Float32 precision.

#### `toUInt8`

```lin
val toUInt8 = (v: UInt64): UInt8
```

Integer narrowing casts. Each truncates its input to the target width with two's-complement
semantics. Every width has TWO overloads, distinguished by argument type (ADR-074/075):
  * a `UInt64` overload — for an already-unsigned value (or one masked down to a byte/word);
    any narrower UNSIGNED integer widens into it without losing range, then truncates.
  * an `Int64` overload — for a signed/computed integer; a value computed in `Int64` (or any
    narrower SIGNED integer) cannot reach the `UInt64` overload (`Int64 -> UInt64` is not an
    implicit coercion — it could wrap a negative), so it resolves here. Use this to store a wide
    computed result into a narrow field (e.g. a calendar `month: UInt8` derived from date math).
Both produce identical low bits; the overload just records whether the source was unsigned or
signed. Truncation never fails; an out-of-range value silently keeps its low bits.
Truncate `v` to a UInt8 (low 8 bits).

**Example:**

```lin
toUInt8(0x1FF)   // 255   (unsigned source)
```

**Example:**

```lin
toUInt8(300)     // 44    (signed source)
```

#### `toUInt8`

```lin
val toUInt8 = (v: Int64): UInt8
```


#### `toInt8`

```lin
val toInt8 = (v: UInt64): Int8
```

Truncate `v` to an Int8 (low 8 bits, signed).

#### `toInt8`

```lin
val toInt8 = (v: Int64): Int8
```


#### `toUInt16`

```lin
val toUInt16 = (v: UInt64): UInt16
```

Truncate `v` to a UInt16 (low 16 bits).

#### `toUInt16`

```lin
val toUInt16 = (v: Int64): UInt16
```


#### `toInt16`

```lin
val toInt16 = (v: UInt64): Int16
```

Truncate `v` to an Int16 (low 16 bits, signed).

#### `toInt16`

```lin
val toInt16 = (v: Int64): Int16
```


#### `toUInt32`

```lin
val toUInt32 = (v: UInt64): UInt32
```

Truncate `v` to a UInt32 (low 32 bits).

#### `toUInt32`

```lin
val toUInt32 = (v: Int64): UInt32
```


#### `toInt64`

```lin
val toInt64 = (v: UInt64): Int64
```

Reinterpret `v` as a signed Int64 (same bit pattern).
- **`v`** — the value to convert (taken as UInt64).

#### `toUInt64`

```lin
val toUInt64 = (v: UInt64): UInt64
```

Keep `v` as a UInt64: identity for an unsigned source, or the signed→unsigned bit-reinterpret
(deliberately not an implicit coercion) for a signed `Int64` source.

#### `toUInt64`

```lin
val toUInt64 = (v: Int64): UInt64
```


#### `isInt32`

```lin
val isInt32 = (s: String): Boolean
```

Test whether `s` is a valid base-10 Int32.
- **`s`** — the string to test.
- **Returns** `true` if `s` parses as an Int32, otherwise `false`.

#### `isFloat64`

```lin
val isFloat64 = (s: String): Boolean
```

Test whether `s` is a valid Float64.
- **`s`** — the string to test.
- **Returns** `true` if `s` parses as a Float64, otherwise `false`.

#### `tryParseInt32`

```lin
val tryParseInt32 = (s: String): Int32 | Null
```

Parse `s` to an Int32, narrowing to `null` on failure so callers can test with a plain
`== null` / `is Int32` instead of an untyped `AnyVal` read.
- **`s`** — the string to parse.
- **Returns** the parsed Int32, or `null` if `s` is not a valid integer.

**Example:**

```lin
tryParseInt32("bad")   // null
```

#### `tryParseInt64`

```lin
val tryParseInt64 = (s: String): Int64 | Null
```

- **Returns** the parsed Int64, or `null` if `s` is not a valid integer.

#### `tryParseUInt8`

```lin
val tryParseUInt8 = (s: String): UInt8 | Null
```

- **Returns** the parsed UInt8, or `null` if `s` is not a valid UInt8.

#### `tryParseUInt16`

```lin
val tryParseUInt16 = (s: String): UInt16 | Null
```

- **Returns** the parsed UInt16, or `null` if `s` is not a valid UInt16.

#### `tryParseUInt32`

```lin
val tryParseUInt32 = (s: String): UInt32 | Null
```

- **Returns** the parsed UInt32, or `null` if `s` is not a valid UInt32.

#### `tryParseUInt64`

```lin
val tryParseUInt64 = (s: String): UInt64 | Null
```

- **Returns** the parsed UInt64, or `null` if `s` is not a valid UInt64.

#### `tryParseFloat32`

```lin
val tryParseFloat32 = (s: String): Float32 | Null
```

- **Returns** the parsed Float32, or `null` if `s` is not a valid float.

#### `tryParseFloat64`

```lin
val tryParseFloat64 = (s: String): Float64 | Null
```

Parse `s` to a Float64, narrowing to `null` on failure.
- **`s`** — the string to parse.
- **Returns** the parsed Float64, or `null` if `s` is not a valid float.
