#!/usr/bin/env python3
"""Extract the inline Lin programs of an integration-test file into a directory, one `.lin` file each.

    scripts/extract-inline-programs.py <out-dir> [crates/lin/tests/integration.rs]

A program is a Rust raw string literal (`r#"..."#`) that starts with `import`. One passed to `format!` has its
`{{` / `}}` escapes undone; one that still holds a `{placeholder}` after that (a value filled in at run time) is
skipped, as is one that imports a test-local module (`"./..."`, `"/tmp/..."`, a `{}` path) or declares symbols of the
reserved `import foreign "lin-runtime"` path (only the stdlib's audited runtime symbols have a known ownership, and a
test that invents one only type-checks it). The files are named
after the test function the literal is in (`<fn>__<n>.lin`). Used by `scripts/rc-untaken-check.sh`, which builds
them so the ownership gate sees every shape the integration tests compile.
"""
import os
import re
import sys

out = sys.argv[1]
src_path = sys.argv[2] if len(sys.argv) > 2 else "crates/lin/tests/integration.rs"
src = open(src_path).read()
os.makedirs(out, exist_ok=True)

fn_starts = [(m.start(), m.group(1)) for m in re.finditer(r"\bfn ([A-Za-z0-9_]+)\s*\(", src)]


def enclosing_fn(pos):
    name = "top"
    for start, n in fn_starts:
        if start > pos:
            break
        name = n
    return name


written = skipped = 0
counts = {}
for m in re.finditer(r'r#"(.*?)"#', src, re.S):
    body = m.group(1)
    if not body.lstrip().startswith("import"):
        continue
    before = src[max(0, m.start() - 40):m.start()]
    if "format!(" in before:
        if re.search(r"(?<!\{)\{[A-Za-z0-9_:?]*\}(?!\})", body):
            skipped += 1
            continue
        body = body.replace("{{", "{").replace("}}", "}")
    if re.search(r'from "(\./|/tmp/|\{)', body) or "{LIB}" in body or 'import foreign "lin-runtime"' in body:
        skipped += 1
        continue
    fn = enclosing_fn(m.start())
    counts[fn] = counts.get(fn, 0) + 1
    with open(os.path.join(out, f"{fn}__{counts[fn]}.lin"), "w") as f:
        f.write(body if body.endswith("\n") else body + "\n")
    written += 1
print(f"extracted {written} inline programs ({skipped} skipped) from {src_path}", file=sys.stderr)
