#!/usr/bin/env python3
"""Benchmark IR snapshot gate (simplification programme, stage 0).

Timing on a shared machine is too noisy to catch small performance regressions (PERFORMANCE.md
5.20 and 5.24 both say so), but the *shape* of the generated code is deterministic. For every
benchmark this script builds the program at `LIN_NO_OPT=1 LIN_EMIT_IR=1` and records, for every
function the benchmark defines itself (std library functions are excluded), how many call sites of
each runtime function `@lin_*` it contains. That is a stable proxy for boxing, allocation,
retain/release and hash-lookup traffic in the hot paths.

    scripts/ir_snapshot.py --check    compare against benchmarks/ir-snapshots/ (CI; exit 1 on a rise)
    scripts/ir_snapshot.py --update   rewrite the snapshots (do this in the PR that changes them)
    scripts/ir_snapshot.py --check NAME ...   restrict to some benchmarks

--check fails when a function gains runtime call sites (or a new runtime function appears in it), or
when a benchmark function appears/disappears with runtime calls. A *drop* is reported but does not
fail; bank it with --update so the improvement becomes the new floor. Refactor stages that claim to
be byte-identical should show no diff at all.

Environment: LIN (default target/debug/lin), LIN_SNAPSHOT_JOBS (default 4).
"""
import concurrent.futures
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SNAP_DIR = ROOT / "benchmarks" / "ir-snapshots"
LIN = Path(os.environ.get("LIN", ROOT / "target" / "debug" / "lin"))

LABEL = re.compile(r'^([\w.$-]+):')
DEFINE = re.compile(r'^define .*?@("[^"]+"|[\w.$]+)\(')
CALL = re.compile(r'\b(?:call|invoke)\b[^@\n]*@("lin_[^"]+"|lin_[\w.$]+)\(')


def benchmarks():
    out = sorted((ROOT / "benchmarks").glob("*.lin"))
    for d in sorted((ROOT / "benchmarks" / "compare").iterdir()):
        if d.name == "raptor" or not d.is_dir():
            continue
        out += sorted(d.glob("*.lin"))
    return out


def is_user_function(name):
    # Functions from the embedded stdlib are monomorphised into the module with a `std_` prefix.
    n = name.strip('"')
    # `__cls_wrap*` / `__cls_typed*` are synthesised per closure-creation site and named after the
    # numbered body function, so their names shift whenever unrelated stdlib code changes. `__cls_boxed_*`
    # are numbered in the order the call sites are compiled.
    return not (
        n.startswith("std_")
        or n.startswith("__cls_wrap")
        or n.startswith("__cls_typed")
        or n.startswith("__cls_boxed")
        or n.startswith("lin_")
        or n.startswith("llvm.")
    )


# Declaration identity (stage 3) puts a module tag (`Tree@f65b9df113bf`) and type-content hashes
# (`__sumdesc_9150f6..._`) into some symbol names. They are names, not code, and they change
# whenever an unrelated type or source line changes, so strip them: the snapshot records WHICH
# runtime calls each function makes, not what its helpers happen to be called. The `__g<n>` of a
# generic specialisation is stripped too, so functions that then share a name have their counts added.
_TAG = re.compile(r"([A-Za-z0-9_])@[0-9a-f]{12}")
_HASH = re.compile(r"_[0-9a-f]{14,16}(?![0-9a-z])")
_SPEC = re.compile(r"__g[0-9]+(?![0-9A-Za-z])")
# Conversion and cleanup-block release helpers are numbered in the order they are first needed.
_CONVERT = re.compile(r"(__lin_convert|__lin_unwind_release)_[0-9]+")
_QUOTED = re.compile(r'@"([A-Za-z0-9_.$]+)"')


def normalise_names(text):
    text = _TAG.sub(r"\1", text)
    text = _HASH.sub("_H", text)
    text = _SPEC.sub("", text)
    text = _CONVERT.sub(r"\1", text)
    return _QUOTED.sub(r"@\1", text)


def summarise(ll_text):
    ll_text = normalise_names(ll_text)
    funcs = {}
    cur = None
    cleanup = False
    for line in ll_text.splitlines():
        m = DEFINE.match(line)
        if m:
            cleanup = False
            cur = m.group(1).strip('"')
            if not is_user_function(cur):
                cur = None
            else:
                funcs.setdefault(cur, {})
            continue
        if line.startswith("}"):
            cur = None
            continue
        label = LABEL.match(line)
        if label:
            # cleanup blocks (and the helper blocks their inline releases create) are emitted last
            cleanup = cleanup or label.group(1).startswith("unwind")
            continue
        if cur is not None and not cleanup:
            for c in CALL.finditer(line):
                name = c.group(1).strip('"')
                funcs[cur][name] = funcs[cur].get(name, 0) + 1
    return {f: calls for f, calls in funcs.items() if calls}


def snapshot_text(summary):
    lines = []
    for f in sorted(summary):
        calls = " ".join(f"{k}={v}" for k, v in sorted(summary[f].items()))
        lines.append(f"{f}: {calls}")
    return "\n".join(lines) + "\n"


def parse_snapshot(text):
    out = {}
    for line in text.splitlines():
        if not line.strip():
            continue
        f, _, calls = line.partition(": ")
        out[f] = {k: int(v) for k, v in (c.split("=") for c in calls.split())}
    return out


def build_one(src):
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / "bench"
        env = dict(os.environ, LIN_NO_OPT="1", LIN_EMIT_IR="1")
        r = subprocess.run([str(LIN), "build", str(src), "-o", str(exe)], capture_output=True, text=True, env=env, cwd=ROOT)
        ll = Path(str(exe) + ".ll")
        if r.returncode != 0 or not ll.exists():
            return src, None, r.stderr[-400:]
        return src, summarise(ll.read_text()), ""


def name_of(src):
    rel = src.relative_to(ROOT / "benchmarks")
    return "__".join(rel.with_suffix("").parts)


def main():
    args = sys.argv[1:]
    if not args or args[0] not in ("--check", "--update"):
        print(__doc__)
        return 2
    mode, only = args[0], args[1:]
    srcs = [s for s in benchmarks() if not only or any(o in name_of(s) for o in only)]
    jobs = int(os.environ.get("LIN_SNAPSHOT_JOBS", "4"))
    SNAP_DIR.mkdir(parents=True, exist_ok=True)
    failed = []
    drops = []
    with concurrent.futures.ThreadPoolExecutor(jobs) as ex:
        results = list(ex.map(build_one, srcs))
    for src, summary, err in sorted(results, key=lambda r: name_of(r[0])):
        name = name_of(src)
        snap = SNAP_DIR / f"{name}.txt"
        if summary is None:
            failed.append(f"{name}: build failed: {err.strip()}")
            continue
        if mode == "--update":
            snap.write_text(snapshot_text(summary))
            continue
        if not snap.exists():
            failed.append(f"{name}: no snapshot (run scripts/ir_snapshot.py --update)")
            continue
        old = parse_snapshot(snap.read_text())
        for f in sorted(set(old) | set(summary)):
            o, n = old.get(f, {}), summary.get(f, {})
            for callee in sorted(set(o) | set(n)):
                a, b = o.get(callee, 0), n.get(callee, 0)
                if b > a:
                    failed.append(f"{name}: {f}: {callee} {a} -> {b} (rise)")
                elif b < a:
                    drops.append(f"{name}: {f}: {callee} {a} -> {b}")
    if mode == "--update":
        print(f"updated {len(srcs)} snapshots in {SNAP_DIR.relative_to(ROOT)}")
        return 1 if failed else 0
    for d in drops:
        print("drop (bank with --update):", d)
    for f in failed:
        print("FAIL:", f)
    if failed:
        print(f"\n{len(failed)} runtime-call rise(s). If intended, run scripts/ir_snapshot.py --update and explain in the PR.")
        return 1
    print(f"IR snapshots OK ({len(srcs)} benchmarks, {len(drops)} drop(s))")
    return 0


if __name__ == "__main__":
    sys.exit(main())
