# std/archive

std/archive — split a tar archive out of a byte stream, one entry at a time.

A tar archive is a flat sequence of 512-byte-aligned (header + body) records. These functions turn
a `Stream<UInt8[]>` into archive entries without buffering the whole archive: the parent stream is
pulled one chunk at a time, so memory stays constant regardless of archive size. A `tar.gz` is just
`gunzip()` (from std/compress) composed with the splitter:

```lin
import { readStream } from "std/stream"
import { gunzip } from "std/compress"
import { entries, header, body } from "std/archive"
import { filter } from "std/iter"
```

```lin
readStream("data.tar.gz")
  .gunzip()
  .entries()
  .filter(e => e.header()["name"].startsWith("data/"))
  .for(e => e.body().collect())
```

`entries` is the composable streaming form: it returns a `Stream<TarEntry>` where each
`TarEntry` is a generation-stamped, refcounted handle to a single archive entry. The header
is always readable (it is copied out when the entry is minted). The body is a one-shot
`Stream<UInt8[]>` valid only while that entry is the archive's CURRENT entry — read or drain
the body before advancing the stream to the next entry. Anything that buffers entries
(`.toArray()`, `.collect()`) expires every body behind it; the headers survive expiry.

Anti-pattern:

```lin
val allEntries = s.entries().toArray()  // all bodies are expired at this point
allEntries[0].body().readText()         // ERROR: entry expired
```

Pattern — process bodies inline:

```lin
s.entries().for(e =>
  val text = e.body().readText()   // drain body while this entry is current
)
```

The lower-level `untar` terminal, `manifest` (headers only), and `files` (buffered bodies)
are also available; see their individual docs below.

Each function consumes the parent stream: it is moved in, and the source binding cannot be used
again afterwards.

The `data` sub-stream handed to an `untar` callback is valid only while that callback runs. The
driver pauses on the current entry, runs your callback, and skips to the next entry the moment it
returns — so you must read or drain `data` inside the callback. It cannot be stored in a field,
var, or array, handed to a worker via `.promise()`, or otherwise outlive the call.

## Reference

#### `TarHeader`

```lin
type TarHeader = { "name": String, "size": Int64, "typeflag": String, "isDir": Boolean }
```

A single tar entry's header metadata.

#### `TarFile`

```lin
type TarFile = { "name": String, "data": UInt8[], "size": Int64, "typeflag": String, "isDir": Boolean }
```

A tar entry together with its fully buffered body (`data`).

#### `untar`

```lin
val untar = <R>(s: Stream<UInt8[]>, body: (TarHeader, Stream<UInt8[]>) => R): Null | Error
```

Drive the whole tar archive on the calling thread in constant memory, calling `body` once per entry.
- **`s`** — the upstream byte stream (moved in; not reusable after the call).
- **`body`** — `body(meta, data)`, called per entry, where `meta` is the entry's `TarHeader` and
  `data` is a byte stream over the entry's body (valid only inside the callback). Its return is ignored.
- **Returns** `Null` on success, or an `Error` if an entry body faulted or a read failed.

#### `manifest`

```lin
val manifest = (s: Stream<UInt8[]>): Stream<TarHeader>
```

Stream each entry's metadata, skipping bodies — a fast, body-free listing.
- **`s`** — the upstream byte stream (moved in).
- **Returns** a `Stream<TarHeader>`; composes with std/iter.

#### `files`

```lin
val files = (s: Stream<UInt8[]>): Stream<TarFile>
```

Stream each entry with its full body buffered into memory. Handy for normal-sized files; prefer
`untar` when entries may be arbitrarily large.
- **`s`** — the upstream byte stream (moved in).
- **Returns** a `Stream<TarFile>`, where each entry's `data` is the body as a `UInt8[]`; composes with std/iter.

#### `entries`

```lin
val entries = (s: Stream<UInt8[]>): Stream<TarEntry>
```

Split a byte stream into a composable stream of `TarEntry` handles — the idiomatic streaming form.

Each `TarEntry` is a generation-stamped, refcounted handle. The header is always readable (fields
are copied out at parse time). The body is a one-shot stream valid only while this entry is the
archive's CURRENT entry. Advancing the `Stream<TarEntry>` (by pulling the next element) expires
all prior bodies. Closing the entries stream early (e.g. stopping a `.for`) does NOT close the
parent upstream immediately; the parent stays open until the last live entry handle drops, at
which point it closes deterministically.

One rule: read or drain `e.body()` before pulling the next `TarEntry`.

- **`s`** — the upstream byte stream (moved in).
- **Returns** a `Stream<TarEntry>` — compose with std/iter.

#### `header`

```lin
val header = (e: TarEntry): TarHeader
```

Extract the header metadata of a `TarEntry`. Safe to call at any time, including after the body
has been consumed or the entry has been expired by archive advancement.
- **`e`** — the entry handle.
- **Returns** `TarHeader` with `name`, `size`, `typeflag`, and `isDir`.

#### `body`

```lin
val body = (e: TarEntry): Stream<UInt8[]>
```

Open the body of a `TarEntry` as a byte stream. One-shot: calling `body` a second time, or calling
it after the archive has advanced to a later entry, returns a stream that immediately yields an
`Error` on first read.
- **`e`** — the entry handle.
- **Returns** `Stream<UInt8[]>` — the body bytes; drain before pulling the next `TarEntry`.

Note: a body handed to `.promise()` races the archive's advancement. Cross-thread reads are
mutex-serialized against the cursor and will typically read as expired (in-band Error on the
first read). Drain the body on the calling thread instead.
