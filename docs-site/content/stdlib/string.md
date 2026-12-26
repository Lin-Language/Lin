# std/string

std/string — string manipulation functions.

All operations are codepoint-aware: indices and lengths count Unicode codepoints, not bytes. The
one exception is `byteAt`, a low-level O(1) UTF-8 byte accessor for fast byte/ASCII scanning.

```lin
import { trim, toUpper, toLower, split, join, replace, replaceAll, contains, startsWith, endsWith, substring, indexOf } from "std/string"
```

## Reference

#### `trim`

```lin
val trim = (s: String): String
```

Remove whitespace from both ends of `s`.
- **`s`** — the string to trim.
- **Returns** `s` with leading and trailing whitespace removed.

**Example:**

```lin
trim("  hello  ")   // "hello"
```

#### `trimStart`

```lin
val trimStart = (s: String): String
```

Remove leading whitespace from `s`.
- **`s`** — the string to trim.
- **Returns** `s` with leading whitespace removed.

#### `trimEnd`

```lin
val trimEnd = (s: String): String
```

Remove trailing whitespace from `s`.
- **`s`** — the string to trim.
- **Returns** `s` with trailing whitespace removed.

#### `toUpper`

```lin
val toUpper = (s: String): String
```

Convert `s` to upper case.
- **`s`** — the string to convert.
- **Returns** the upper-cased string.

**Example:**

```lin
toUpper("hello")   // "HELLO"
```

#### `toLower`

```lin
val toLower = (s: String): String
```

Convert `s` to lower case.
- **`s`** — the string to convert.
- **Returns** the lower-cased string.

**Example:**

```lin
toLower("HELLO")   // "hello"
```

#### `substring`

```lin
val substring = (s: String, start: Int32, end: Int32 = _length(s)): String
```

Extract the substring of `s` from `start` (inclusive) to `end` (exclusive).
- **`s`** — the source string.
- **`start`** — the start index (inclusive).
- **`end`** — the end index (exclusive); defaults to the length of `s`.
- **Returns** the substring between `start` and `end`.

**Example:**

```lin
substring("hello", 1, 3)    // "el"
```

**Example:**

```lin
substring("hello", 2)       // "llo"   (omitted end defaults to length)
```

**Example:**

```lin
substring("hello", 0, -1)   // "hell"  (strip last char)
```

#### `substringBytes`

```lin
val substringBytes = (s: String, start: Int32, end: Int32): String
```

Substring by UTF-8 BYTE offsets: the byte-view companion to `byteAt` and `lengthBytes`. Offsets
must fall on codepoint boundaries (they do when taken from a `byteAt` scan of ASCII delimiters);
an offset inside a character is a runtime error.
Negative offsets count from the byte end; out-of-range offsets clamp.
- **`s`** — the source string.
- **`start`** — the start byte offset (inclusive).
- **`end`** — the end byte offset (exclusive).
- **Returns** the bytes of `s` in `[start, end)` as a string.

**Example:**

```lin
substringBytes("café!", 0, 5)   // "café"  (é is two bytes)
```

#### `indexOf`

```lin
val indexOf = (s: String, needle: String, fromIndex: Int32 = 0): Int32
```

Find the first occurrence of `needle` in `s`, searching from `fromIndex`.
- **`s`** — the string to search.
- **`needle`** — the substring to find.
- **`fromIndex`** — the index to start searching from (default 0).
- **Returns** the index of the first match at or after `fromIndex`, or -1 if not found.

**Example:**

```lin
indexOf("hello world", "o")   // 4
```

**Example:**

```lin
indexOf("abcabc", "bc", 2)    // 4   (search at or after fromIndex)
```

#### `lastIndexOf`

```lin
val lastIndexOf = (s: String, needle: String, fromIndex: Int32 = _length(s)): Int32
```

Find the last occurrence of `needle` in `s`, searching backwards from `fromIndex`.
- **`s`** — the string to search.
- **`needle`** — the substring to find.
- **`fromIndex`** — the index to start searching back from (default the length of `s`).
- **Returns** the index of the last match at or before `fromIndex`, or -1 if not found.

**Example:**

```lin
lastIndexOf("hello world", "o")  // 7
```

**Example:**

```lin
lastIndexOf("abcabc", "bc", 2)   // 1   (search at or before fromIndex)
```

#### `isBlank`

```lin
val isBlank = (s: String): Boolean
```

Test whether `s` is empty or contains only whitespace.
- **`s`** — the string to test.
- **Returns** `true` if `s` is blank, otherwise `false`.

#### `contains`

```lin
val contains = (s: String, needle: String): Boolean
```

Test whether `s` contains `needle` anywhere.
- **`s`** — the string to search.
- **`needle`** — the substring to look for.
- **Returns** `true` if `needle` occurs in `s`, otherwise `false`.

**Example:**

```lin
contains("hello world", "world")   // true
```

#### `startsWith`

```lin
val startsWith = (s: String, prefix: String): Boolean
```

Test whether `s` begins with `prefix`.
- **`s`** — the string to test.
- **`prefix`** — the prefix to check for.
- **Returns** `true` if `s` starts with `prefix`, otherwise `false`.

**Example:**

```lin
startsWith("hello", "hel")   // true
```

#### `endsWith`

```lin
val endsWith = (s: String, suffix: String): Boolean
```

Test whether `s` ends with `suffix`.
- **`s`** — the string to test.
- **`suffix`** — the suffix to check for.
- **Returns** `true` if `s` ends with `suffix`, otherwise `false`.

**Example:**

```lin
endsWith("hello", "llo")   // true
```

#### `split`

```lin
val split = (s: String, delimiter: String): String[]
```

Split `s` into parts on each occurrence of `delimiter`. An empty `delimiter` splits `s` into
its individual Unicode code points, with no leading or trailing empty strings (so
`split("", "")` is `[]`).
- **`s`** — the string to split.
- **`delimiter`** — the separator to split on; `""` splits into code points.
- **Returns** the array of pieces between delimiters.

**Example:**

```lin
split("a,b,c", ",")   // ["a", "b", "c"]
```

**Example:**

```lin
split("abc", "")   // ["a", "b", "c"]
```

#### `join`

```lin
val join = (arr: String[], separator: String): String
```

Concatenate the strings in `arr`, inserting `separator` between adjacent elements.
- **`arr`** — the strings to join.
- **`separator`** — the text placed between elements.
- **Returns** the joined string.

**Example:**

```lin
join(["a", "b", "c"], ",")   // "a,b,c"
```

#### `replace`

```lin
val replace = (s: String, pattern: String, replacement: String): String
```

Replace the first occurrence of `pattern` in `s` with `replacement`.
- **`s`** — the source string.
- **`pattern`** — the substring to replace.
- **`replacement`** — the text to substitute in.
- **Returns** `s` with the first match of `pattern` replaced, or `s` unchanged if `pattern` is absent.

**Example:**

```lin
replace("hello world", "world", "Lin")   // "hello Lin"
```

#### `replaceAll`

```lin
val replaceAll = (s: String, pattern: String, replacement: String): String
```

Replace every occurrence of `pattern` in `s` with `replacement`.
- **`s`** — the source string.
- **`pattern`** — the substring to replace.
- **`replacement`** — the text to substitute in.
- **Returns** `s` with all matches of `pattern` replaced.

**Example:**

```lin
replaceAll("aabbcc", "b", "x")   // "aaxxcc"
```

#### `repeat`

```lin
val repeat = (s: String, count: Int32): String
```

Repeat `s` `count` times.
- **`s`** — the string to repeat.
- **`count`** — the number of copies to concatenate.
- **Returns** the concatenation of `count` copies of `s`.

**Example:**

```lin
repeat("-", 5)   // "-----"
```

#### `at`

```lin
val at = (s: String, index: Int32): String
```

Get the character at codepoint `index`. A negative `index` counts back from the end
(codepoint-wise, consistent with `charCode`/`codePointAt`).
- **`s`** — the source string.
- **`index`** — the codepoint index; negative counts from the end.
- **Returns** the single-character string at the (resolved) index, or "" if out of range.

**Example:**

```lin
at("hello", 0)    // "h"
```

**Example:**

```lin
at("hello", -1)   // "o"
```

**Example:**

```lin
at("café", -1)    // "é"   (last codepoint, not last byte)
```

#### `charCode`

```lin
val charCode = (s: String, index: Int32): Int32
```

Get the numeric Unicode code point at character index `index` (alias of `codePointAt`). A negative
index counts from the end codepoint-wise (`-1` is the last codepoint); an out-of-range index returns
-1. O(1) once the string is known to be all ASCII (the runtime caches that in the string header after repeated scanning), O(n) otherwise — `byteAt` is always O(1) and byte-indexed.
- **`s`** — the source string.
- **`index`** — the character (code-point) index; negative counts from the end.
- **Returns** the code point value at `index`, or -1 if out of range.

**Example:**

```lin
charCode("café", 3)   // 233   (é)
```

**Example:**

```lin
charCode("hi", -1)    // 105   (i, counting from the end)
```

#### `byteAt`

```lin
val byteAt = (s: String, index: Int32): Int32
```

Get the UTF-8 byte at byte-index `index` in O(1). Use this for fast byte/ASCII
scanning: a loop over `0..length(s)` with `byteAt` is O(n) for any text, whereas the same loop
with `charCode` (code-point indexed) is O(n²) on non-ASCII text. For ASCII text the two agree.
- **`s`** — the source string.
- **`index`** — the byte index.
- **Returns** the byte value at `index`, or -1 if out of range.

**Example:**

```lin
byteAt("ABC", 0)   // 65
```

**Example:**

```lin
byteAt("AB", 5)    // -1
```

#### `lengthBytes`

```lin
val lengthBytes = (s: String): Int32
```

The number of UTF-8 bytes in `s`, in O(1) (the runtime stores it). This is the byte-view
companion to `byteAt`: a `0..lengthBytes(s)` loop with `byteAt` is the canonical O(n) byte scan.
Contrast `length`, which counts Unicode codepoints. For ASCII the two agree; for multi-byte text
`lengthBytes` is larger.
- **`s`** — the source string.
- **Returns** the UTF-8 byte count.

**Example:**

```lin
lengthBytes("AB")    // 2
```

**Example:**

```lin
lengthBytes("café")  // 5  (é is two UTF-8 bytes; `length` is 4)
```

#### `fromCharCode`

```lin
val fromCharCode = (code: Int32): String
```

Build a single-character string from a Unicode code point.
- **`code`** — the code point value.
- **Returns** the one-character string for `code`.

**Example:**

```lin
fromCharCode(65)   // "A"
```

#### `lines`

```lin
val lines = (s: String): String[]
```

Split `s` into its lines on `\n`, `\r\n`, or `\r`; terminators are not included.
- **`s`** — the source string.
- **Returns** the array of lines.

**Example:**

```lin
lines("a\r\nb\rc\nd")   // ["a", "b", "c", "d"]
```

#### `codePointAt`

```lin
val codePointAt = (s: String, index: Int32): Int32
```

Get the Unicode code point at character index `index`.
- **`s`** — the source string.
- **`index`** — the character (code-point) index.
- **Returns** the code point value at `index`.

**Example:**

```lin
codePointAt("A", 0)   // 65
```

#### `fromCodePoints`

```lin
val fromCodePoints = (codes: Int32[]): String
```

Build a string from an array of Unicode code points.
- **`codes`** — the code point values, in order.
- **Returns** the concatenation of the corresponding characters.

#### `padStart`

```lin
val padStart = (s: String, width: Int32, pad: String = " "): String
```

Left-pad `s` with `pad` until it is at least `width` characters wide.
- **`s`** — the string to pad.
- **`width`** — the minimum target width.
- **`pad`** — the padding string repeated on the left (default a single space).
- **Returns** `s` padded on the left, or `s` unchanged if it is already at least `width` wide (or `pad` is empty).

**Example:**

```lin
padStart("42", 5, "0")   // "00042"
```

**Example:**

```lin
padStart("5", 3)         // "  5"    (pad defaults to a space)
```

#### `padEnd`

```lin
val padEnd = (s: String, width: Int32, pad: String = " "): String
```

Right-pad `s` with `pad` until it is at least `width` characters wide.
- **`s`** — the string to pad.
- **`width`** — the minimum target width.
- **`pad`** — the padding string repeated on the right (default a single space).
- **Returns** `s` padded on the right, or `s` unchanged if it is already at least `width` wide (or `pad` is empty).

**Example:**

```lin
padEnd("hi", 5, ".")   // "hi..."
```

#### `stripIndent`

```lin
val stripIndent = (s: String): String
```

Remove the common leading indentation from a multi-line string, so a literal can be indented to
match the surrounding code. The first line is ignored when computing the indent (it sits right
after the opening quote) and has its leading whitespace trimmed; every later line loses the
smallest leading-whitespace width found among the non-blank lines. Whitespace-only lines come
out empty, and a leading blank line and a trailing whitespace-only line are dropped. Each
whitespace character counts as 1 (tabs and spaces are not normalised), and an interpolated
value containing newlines takes part in the indent calculation.
- **`s`** — the multi-line string.
- **Returns** `s` with the common indentation removed.

**Example:**

```lin
"a\n  b\n  c".stripIndent()            // "a\nb\nc"
```

**Example:**

```lin
"\n  one\n    two\n  ".stripIndent()   // "one\n  two"
```

#### `stripMargin`

```lin
val stripMargin = (s: String, marker: String = "|"): String
```

On each line, remove the leading whitespace and then `marker`, if the line has one; lines
without the marker are left unchanged. Unlike `stripIndent` this is explicit, so content that
should start with whitespace is kept. A leading blank line and a trailing whitespace-only line
are dropped.
- **`s`** — the multi-line string.
- **`marker`** — the margin marker (default `"|"`).
- **Returns** `s` with the margins removed.

**Example:**

```lin
"a\n |b\n |  c".stripMargin()   // "a\nb\n  c"
```

#### `fromUtf8`

```lin
val fromUtf8 = (bytes: UInt8[]): String | Error
```

Decode a `UInt8[]` of UTF-8 bytes into a validated `String`. This is the inverse of `byteAt`:
where `byteAt` walks a `String`'s UTF-8 bytes, `fromUtf8` reassembles a byte buffer back into a
`String`. Unlike `fromCodePoints` (which treats each Int as a code point and would mojibake
multi-byte sequences), this validates and decodes genuine UTF-8 — use it for bytes that came
from a file, socket, or a base64/percent decode.
- **`bytes`** — the UTF-8 byte buffer to decode.
- **Returns** the decoded string, or an `Error` if `bytes` are not well-formed UTF-8 or are more than
  4 GB.

#### `toString`

```lin
val toString = (x: AnyVal): String
```

Render any JSON value as its string representation.
- **`x`** — the value to stringify.
- **Returns** the string form of `x`. Floats use the shortest round-trip decimal at their own
  precision (a `Float32` `0.1` shows `0.1`) and whole floats keep `.0` (`1.0`), also when nested
  in objects, maps and arrays.

**Example:**

```lin
toString(42)        // "42"
```

**Example:**

```lin
toString(true)      // "true"
```

**Example:**

```lin
toString([1, 2])    // "[1, 2]"
```
