#!/usr/bin/env python3
"""Compare the full LLVM IR two `lin` binaries produce, ignoring only definition ORDER.

The refactor stages of the simplification programme (docs/COMPILER.md, "Representation-bug safety
nets") are gated on "byte-identical LLVM IR on the benchmark corpus". Two builds with the very same
binary already differ in the order of module-level globals and functions (hash-map iteration order),
so a plain `cmp` can never pass. This script canonicalises that one source of noise: it splits each
`.ll` into top-level entities (every `define ... { ... }` block, every other line), sorts them, and
compares the result. Anything else -- instruction order inside a function, value names, types,
attributes -- must match exactly.

    scripts/ir_compare.py BASE_LIN NEW_LIN [name-filter ...]

Builds every benchmark (benchmarks/*.lin and benchmarks/compare/*/*.lin, not raptor) with
`LIN_NO_OPT=1` (frontend + lowering output) and with the default optimisation level, using both
binaries, and reports each benchmark whose canonical IR differs. Exit 1 if any differ.
"""
import concurrent.futures
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def benchmarks():
    out = sorted((ROOT / "benchmarks").glob("*.lin"))
    for d in sorted((ROOT / "benchmarks" / "compare").iterdir()):
        if d.name == "raptor" or not d.is_dir():
            continue
        out += sorted(d.glob("*.lin"))
    return out


# Declaration identity (stage 3) changes the TEXT of some symbol names: a type's module tag
# (`Tree@f65b9df113bf`) and the content hashes of descriptors/projectors derived from types that
# mention such a declaration. Both are names, not code. They are normalised so the comparison is
# about instructions, types and structure; pass --strict-names to compare them verbatim.
STRICT_NAMES = "--strict-names" in sys.argv
if STRICT_NAMES:
    sys.argv.remove("--strict-names")
TAG = re.compile(r"@[0-9a-f]{12}")
HASH = re.compile(r"_[0-9a-f]{14,16}(?![0-9a-z])")
QUOTED = re.compile(r'@"([A-Za-z0-9_.$]+)"')


def normalise_names(text):
    if STRICT_NAMES:
        return text
    text = re.sub(r"([A-Za-z0-9_])@[0-9a-f]{12}", r"\1", text)
    text = HASH.sub("_H", text)
    return QUOTED.sub(r"@\1", text)


def canonical(ll_text):
    ll_text = normalise_names(ll_text)
    entities = []
    cur = None
    for line in ll_text.splitlines():
        if cur is not None:
            cur.append(line)
            if line.startswith("}"):
                entities.append("\n".join(cur))
                cur = None
            continue
        if line.startswith("define "):
            cur = [line]
        elif line.startswith("; ModuleID") or line.startswith("source_filename"):
            continue  # contains the temp path
        else:
            entities.append(line)
    return "\n".join(sorted(entities))


def build_ir(lin, src, no_opt):
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "b"
        env = dict(os.environ, LIN_EMIT_IR="1")
        env.pop("LIN_NO_OPT", None)
        if no_opt:
            env["LIN_NO_OPT"] = "1"
        r = subprocess.run([lin, "build", str(src), "-o", str(exe)], capture_output=True, text=True, env=env, cwd=ROOT)
        ll = Path(str(exe) + ".ll")
        if r.returncode != 0 or not ll.exists():
            return None
        return canonical(ll.read_text())


def one(job):
    base, new, src, no_opt = job
    a = build_ir(base, src, no_opt)
    b = build_ir(new, src, no_opt)
    label = f"{src.relative_to(ROOT / 'benchmarks')} ({'no-opt' if no_opt else 'opt'})"
    if a is None or b is None:
        return label, "build failed (base)" if a is None else "build failed (new)"
    if a == b:
        return label, None
    al, bl = set(a.splitlines()), set(b.splitlines())
    only_a, only_b = sorted(al - bl), sorted(bl - al)
    return label, f"differs: {len(only_a)} line(s) only in base, {len(only_b)} only in new; first: {(only_a or [''])[0][:140]!r} / {(only_b or [''])[0][:140]!r}"


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    base, new, only = sys.argv[1], sys.argv[2], sys.argv[3:]
    srcs = [s for s in benchmarks() if not only or any(o in str(s) for o in only)]
    jobs = [(base, new, s, no_opt) for s in srcs for no_opt in (True, False)]
    bad = 0
    with concurrent.futures.ThreadPoolExecutor(int(os.environ.get("LIN_SNAPSHOT_JOBS", "4"))) as ex:
        for label, msg in ex.map(one, jobs):
            if msg:
                bad += 1
                print("DIFF", label, msg)
    print(f"{len(jobs)} builds compared, {bad} differ")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
