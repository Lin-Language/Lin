# std/csv

std/csv — RFC 4180 CSV reader and writer.

A CSV document is a sequence of records, each a sequence of String fields. Field values are
never coerced — every field is a String, since CSV has no types. Quoted fields, embedded
delimiters and newlines, and the `""` quote-escape are all handled per RFC 4180. The eager API
(`parse`/`parseWithHeader`/`stringify`/`stringifyRecords`) reads a whole document at once; the
streaming API (`rows`/`recordRows`) is a quote-aware row assembler over a byte stream.

## Reference

### options

#### `CsvOptions`

```lin
type CsvOptions = { "delimiter": String | Null, "trim": Boolean | Null, "columns": String[] | Null }
```

Parser/serialiser options; all keys optional (an omitted key reads as `Null`, taking the
default). `delimiter` must be a single ASCII byte that is not `"`/CR/LF; `trim` strips ASCII
space/tab from unquoted fields. `columns`, when present, limits `recordRows` to only the named
columns (others are never allocated) and sets which columns `stringifyRecords` writes, in order.

### eager parse

#### `parse`

```lin
val parse = (s: String, opts: CsvOptions = {}): String[][] | Error
```

Parse a CSV document into positional records (a list of rows, each a list of String fields).
Quoted fields, embedded delimiters and newlines, and the `""` quote-escape are handled per
RFC 4180; fields are never coerced, so every field is a String. Text after a closing quote is part
of the field.
- **`s`** — the CSV text.
- **`opts`** — accepts `{ delimiter, trim }`. `delimiter` defaults to `,` and must be a single
             character that is not `"`, CR, or LF; `trim`, when true, strips leading and trailing
             ASCII spaces and tabs from unquoted fields.
- **Returns** the parsed rows, or an Error on an invalid delimiter option or malformed input (an
         unterminated quoted field or a stray quote).

**Example:**

```lin
parse("a,b\n1,2")  // [["a", "b"], ["1", "2"]]
```

### header records

#### `parseWithHeader`

```lin
val parseWithHeader = (s: String, opts: CsvOptions = {}): { String: String }[] | Error
```

Parse a CSV document whose first row is a header, mapping each subsequent data row to a
`{ header: field }` record. Last-wins on duplicate headers; lenient on ragged rows (short rows
omit trailing keys, extra fields are dropped).
- **`s`** — the CSV text (first row treated as the header).
- **`opts`** — optional options, as for `parse`.
- **Returns** the data rows as keyed records (empty if there is only a header / no rows), or an Error
         if the underlying parse fails.

### stringify

#### `stringify`

```lin
val stringify = (csvRows: String[][], opts: CsvOptions = {}): String
```

Serialize positional rows to a CSV document. A field is quoted only when it contains the
delimiter, a `"`, a CR, or an LF (embedded `"` is doubled); rows are LF-terminated.
- **`csvRows`** — the rows to render (each a list of String fields).
- **`opts`** — accepts `{ delimiter }`; the delimiter defaults to `,`.
- **Returns** the CSV text, or "" for no rows.

#### `stringifyRecords`

```lin
val stringifyRecords = (records: { String: String }[], opts: CsvOptions = {}): String
```

Serialize keyed records to a CSV document with a header row. A record missing a column emits an
empty field.
- **`records`** — the records to render.
- **`opts`** — accepts `{ delimiter, columns }`; the delimiter defaults to `,`. `columns` names
                the columns to write, in that order, and other fields are left out. When it is
                omitted or empty, every key is written, in first-seen order.
- **Returns** the CSV text (header line first), or "" for no records.

### streaming adapters

#### `rows`

```lin
val rows = (src: Stream<UInt8[]>, opts: CsvOptions = {}): Stream<String[]>
```

Lazily parse a byte stream into a stream of CSV rows (`String[]` per row), quote-aware so a
quoted field may span newlines without splitting the row. Memory is bounded; a malformed input
(an unterminated quote, or a field which is not valid UTF-8) surfaces as an `Error` at the
terminal, as does an invalid delimiter.
- **`src`** — the source byte stream (e.g. from `readStream`).
- **`opts`** — accepts `{ delimiter, trim }`; the delimiter defaults to "," and is restricted as for
             `parse`.
- **Returns** a `Stream<String[]>` of rows.

#### `recordRows`

```lin
val recordRows = (src: Stream<UInt8[]>, opts: CsvOptions = {}): Stream<{ String: String }>
```

Lazily parse a byte stream into a stream of keyed records, using the first row as the header.
Each subsequent row becomes a record keyed by the header columns. The header is consumed on the
first pull and held for the life of the pipeline. A record with a field which is not valid UTF-8
surfaces as an `Error` at the terminal, as for `rows`.
- **`src`** — the source byte stream.
- **`opts`** — accepts `{ delimiter, trim, columns }`; the delimiter defaults to ",". When
             `columns` is provided, only those header columns are materialized per row (others
             are never allocated), which reduces memory for files with many unused columns.
- **Returns** a `Stream` yielding `{ String: String }` records.
