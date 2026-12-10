#!/usr/bin/env bash
# Fails if `rc_insert` leaves ANY ownership class "untaken" (unmodelled) over the test corpus.
#
# `rc_insert` is the sole source of reference counting (ADR-126): the lowerer emits none, so a class the
# pass does not model would get no RC at all. A compilation stops on one with an internal compiler error
# that names the function, the type and the reason. Under `LIN_RC_INSERT_STATS=1` the pass counts instead
# of stopping, which is what this gate reads, so a new conversion, intrinsic or instruction whose
# ownership `rc_insert` does not model shows up here as a non-zero count, named by its reason, over the
# whole corpus at once.
#
# Usage: scripts/rc-untaken-check.sh [path/to/lin]        (default target/debug/lin)
#   RC_UNTAKEN_PATHS=...     `lin test` paths to measure (default: the corpus CI runs with LIN_VERIFY_RC,
#                            plus docs-site/exercises/)
#   RC_UNTAKEN_PROGRAMS=...  programs to `lin build` (default: benchmarks/, the compare workloads, each example
#                            project's main.lin and the docs-site programs; set it empty to skip)
#   RC_UNTAKEN_BUDGET=n    allow up to n untaken classes (for bisecting locally; CI leaves it at 0)
# Find the offenders by building or testing the program without `LIN_RC_INSERT_STATS` (the internal compiler
# error lists each class with its function, type and reason) or with `LIN_RC_INSERT_WHY=bad` (`[rc-bad]` lines
# for every untaken class; `=1` lists only the array ones, `=all` adds the `[rc-why]` use lines).
# A corpus file that fails to COMPILE fails this gate: its classes would silently drop out of the count.
set -euo pipefail
cd "$(dirname "$0")/.."
LIN=${1:-target/debug/lin}
paths=${RC_UNTAKEN_PATHS:-"stdlib/ examples/ $(ls -d crates/lin/tests/*/ | tr '\n' ' ') benchmarks/compare/raptor/lin-manually-typed docs-site/exercises/"}
# Programs with no test file of their own are BUILT (rc_insert runs before LLVM, so `--no-opt` changes nothing it
# sees): every benchmark, the compare workloads, each example project's entry point and the docs-site programs.
progs=${RC_UNTAKEN_PROGRAMS-"$(ls benchmarks/*.lin benchmarks/compare/*/*.lin benchmarks/compare/raptor/lin-manually-typed/src/bench*.lin examples/*/main.lin docs-site/builder/main.lin docs-site/builder/gen-stdlib.lin docs-site/examples/*.lin 2>/dev/null | tr '\n' ' ')"}
log=$(mktemp)
out=$(mktemp -d)
trap 'rm -rf "$log" "$out"' EXIT
# A failing test is not this gate's business: the stats lines are printed by every compilation.
# shellcheck disable=SC2086
LIN_RC_INSERT_STATS=1 "$LIN" test $paths --timeout 300 < /dev/null > "$log" 2>&1 || true
for p in $progs; do
  # a program that fails to build is counted the way `lin test` reports a compile failure
  LIN_RC_INSERT_STATS=1 "$LIN" build --no-opt "$p" -o "$out/bin" < /dev/null >> "$log" 2>&1 || echo "FAIL (compile) $p" >> "$log"
done
python3 -I - "$log" "${RC_UNTAKEN_BUDGET:-0}" <<'EOF'
import collections, re, sys
log, budget = sys.argv[1], int(sys.argv[2])
classes = taken = 0
reasons = collections.Counter()
pat = re.compile(r"\[rc-insert\] classes (\d+) taken (\d+) .*untaken: (\{.*\})")
compile_failures = []
for line in open(log, errors="replace"):
    if line.startswith("FAIL (compile)"):
        compile_failures.append(line.strip())
    m = pat.search(line)
    if not m:
        continue
    classes += int(m[1])
    taken += int(m[2])
    for k, v in re.findall(r'"([^"]*)": (\d+)', m[3]):
        reasons[k] += int(v)
if classes == 0:
    sys.exit("rc-untaken-check: no [rc-insert] stats lines in the output; did the build or the run fail?")
untaken = classes - taken
print(f"rc_insert: {classes} classes, {taken} taken, {untaken} untaken (allowed {budget})")
for k, v in reasons.most_common():
    print(f"  {v:6d} {k}")
if compile_failures:
    print("\n".join(compile_failures))
    sys.exit(f"rc-untaken-check: {len(compile_failures)} corpus file(s) failed to compile, so their classes are not counted")
if untaken > budget:
    sys.exit(f"rc-untaken-check: {untaken} untaken ownership classes (allowed {budget}). Some instruction's ownership is "
             "not modelled by rc_insert, so compiling that program is an internal compiler error. "
             "Build it without LIN_RC_INSERT_STATS (or with LIN_RC_INSERT_WHY=bad) to see where, and model it in rc_insert.")
EOF
