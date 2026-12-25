#!/usr/bin/env python3
"""Instruction-count check: run once on a batch of changes, before it is merged.

Builds every program in benchmarks/everyday/ and benchmarks/micro_*.lin with the compiler of this tree
and with a base compiler, runs each under callgrind, and lists the programs whose instruction count
rose by more than 2%, or whose output changed. Exits 1 if any did.

    scripts/instruction_check.py                  against origin/master
    scripts/instruction_check.py v2.1.1           against a release or any other ref
    scripts/instruction_check.py master stats     only the programs whose name contains "stats"

No counts are stored in the repository, so branches cannot conflict over them. The base compiler and
its counts are kept in target/instruction-check/<commit>/ and built once per base commit (a release
build, a few minutes the first time). Both sides are counted on the same machine: code is built for
the host CPU, so counts from different machines do not compare. A rise can be what a change is meant to
cost; say so where the change is described.

Instruction counts see added work, not cache misses or branch mispredictions. Needs valgrind, which
cannot decode AVX-512, so both sides are built with LIN_NO_AVX512=1.

Environment: JOBS (default: half the CPUs, at most 16).
"""
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CACHE = ROOT / "target" / "instruction-check"
ARTIFACTS = ["lin", "liblin_runtime.a", "liblin_runtime_shared.a"]
THRESHOLD = 2.0


def git(*args):
    return subprocess.run(["git", "-C", str(ROOT), *args], check=True, capture_output=True, text=True).stdout.strip()


def build_compiler(source, target_dir):
    env = dict(os.environ, CARGO_TARGET_DIR=str(target_dir))
    built = subprocess.run(
        ["cargo", "build", "--release", "--quiet", "-p", "lin", "-p", "lin-runtime", "-p", "lin-runtime-shared"],
        cwd=source, env=env, capture_output=True, text=True,
    )
    if built.returncode:
        sys.exit(f"the compiler at {source} does not build:\n{built.stderr}")
    return target_dir / "release"


def base_compiler(sha):
    """The directory holding the compiler and runtime built at `sha`."""
    kept = CACHE / sha
    if all((kept / name).exists() for name in ARTIFACTS):
        return kept
    print(f"building the base compiler at {sha[:9]}", flush=True)
    tree = CACHE / "tree"
    if tree.exists():
        git("worktree", "remove", "--force", str(tree))
    git("worktree", "add", "--quiet", "--detach", str(tree), sha)
    try:
        built = build_compiler(tree, CACHE / "build")
        kept.mkdir(parents=True, exist_ok=True)
        for name in ARTIFACTS:
            shutil.copy2(built / name, kept / name)
    finally:
        git("worktree", "remove", "--force", str(tree))
    return kept


def count(compiler, source, work):
    """(instructions, hash of standard output) of `source` built by `compiler`, or a string saying what failed."""
    env = dict(
        os.environ,
        TZ="UTC",
        LIN_BUILD_CACHE="0",
        LIN_NO_AVX512="1",
        LIN_LINKER="system",
        LIN_RUNTIME_LIB=str(compiler / "liblin_runtime.a"),
        LIN_RUNTIME_LIB_SHARED=str(compiler / "liblin_runtime_shared.a"),
    )
    work.mkdir(parents=True)
    binary = work / "program"
    try:
        build = subprocess.run([str(compiler / "lin"), "build", str(source), "-o", str(binary)],
                               env=env, capture_output=True, timeout=600)
        if build.returncode:
            return "does not build"
        run = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=/dev/null", str(binary)],
                             cwd=work, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=1500)
        collected = re.search(rb"Collected : (\d+)", run.stderr)
        if run.returncode or not collected:
            return f"fails with status {run.returncode}"
        return [int(collected[1]), hashlib.sha256(run.stdout).hexdigest()]
    except subprocess.TimeoutExpired:
        return "times out"
    finally:
        binary.unlink(missing_ok=True)


def main():
    if shutil.which("valgrind") is None:
        sys.exit("valgrind is not installed")
    ref = sys.argv[1] if len(sys.argv) > 1 else "origin/master"
    wanted = sys.argv[2:]
    sha = git("rev-parse", f"{ref}^{{commit}}")
    jobs = int(os.environ.get("JOBS") or min(16, max(1, (os.cpu_count() or 2) // 2)))

    programs = sorted((ROOT / "benchmarks" / "everyday").glob("*.lin")) + sorted((ROOT / "benchmarks").glob("micro_*.lin"))
    programs = [p for p in programs if not wanted or any(w in p.stem for w in wanted)]
    if not programs:
        sys.exit("no program matches")

    base = base_compiler(sha)
    new = build_compiler(ROOT, ROOT / "target")

    # A base count holds for as long as the program it was taken from is unchanged.
    counts_file = base / "counts.json"
    counts = json.loads(counts_file.read_text()) if counts_file.exists() else {}
    keys = {p: f"{p.relative_to(ROOT)}:{hashlib.sha256(p.read_bytes()).hexdigest()}" for p in programs}

    with tempfile.TemporaryDirectory(prefix="lin-instructions-") as scratch:
        scratch = Path(scratch)

        def measure(program):
            before = counts.get(keys[program]) or count(base, program, scratch / "base" / program.stem)
            return program, before, count(new, program, scratch / "new" / program.stem)

        with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
            results = list(pool.map(measure, programs))

    counts.update({keys[p]: before for p, before, _ in results if isinstance(before, list)})
    counts_file.write_text(json.dumps(counts, indent=0))

    failures, falls, skipped, compared = [], [], [], 0
    for program, before, after in results:
        name = program.stem
        if isinstance(before, str):
            skipped.append(f"{name}: the base {before}")
        elif isinstance(after, str):
            failures.append(f"{name}: {after}")
        else:
            compared += 1
            change = 100 * (after[0] - before[0]) / before[0]
            line = f"{name}: {before[0]:,} -> {after[0]:,} ({change:+.1f}%)"
            if change > THRESHOLD:
                failures.append(line)
            elif change < -THRESHOLD:
                falls.append(line)
            if before[1] != after[1]:
                failures.append(f"{name}: output differs")

    print(f"{compared} programs compared with {ref} ({sha[:9]})")
    for title, lines in (("not compared", skipped), ("fell", falls), ("FAILED", failures)):
        if lines:
            print(f"{title}:")
            for line in lines:
                print(f"  {line}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
