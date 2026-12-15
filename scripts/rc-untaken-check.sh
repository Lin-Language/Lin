#!/usr/bin/env bash
# Fails if `rc_insert` leaves ANY ownership class "untaken" (unmodelled) over the test corpus.
#
# `rc_insert` is the sole source of reference counting (PERFORMANCE.md § Ownership insertion): the lowerer emits none, so a class the
# pass does not model would get no RC at all. A compilation with one fails with an internal compiler error
# that names the function, the type and the reason. `LIN_RC_INSERT_STATS=1` (diagnostics only; the
# compilation still fails) makes every compilation print a stats line first, which is what this gate reads,
# so a new conversion, intrinsic or instruction whose ownership `rc_insert` does not model shows up here as a
# non-zero count, named by its reason, over the whole corpus at once.
#
# Usage: scripts/rc-untaken-check.sh [path/to/lin]        (default target/debug/lin)
#   RC_UNTAKEN_PATHS=...     `lin test` paths to measure (default: the corpus CI runs with LIN_VERIFY_RC,
#                            plus docs-site/exercises/)
#   RC_UNTAKEN_PROGRAMS=...  programs to `lin build` (default: benchmarks/, the compare workloads, each example
#                            project's main.lin and the docs-site programs; set it empty to skip)
#   RC_UNTAKEN_INLINE=0      skip the inline programs of crates/lin/tests/integration.rs (default: build every
#                            one `scripts/extract-inline-programs.py` extracts)
#   RC_UNTAKEN_JOBS=n        parallel builds of the programs and inline programs (default: the CPU count)
#   RC_UNTAKEN_BUDGET=n      allow up to n untaken classes (for bisecting locally; CI leaves it at 0)
# Find the offenders by building or testing the program (the internal compiler error lists each class with its
# function, type and reason) or with `LIN_RC_INSERT_WHY=bad` (`[rc-bad]` lines for every untaken class; `=1`
# lists only the array ones, `=all` adds the `[rc-why]` use lines).
# A corpus file or program that fails to COMPILE fails this gate: its classes would silently drop out of the
# count (a file with an untaken class is reported both ways). The inline programs are exempt from that, since
# many integration tests compile a program that is meant to be rejected; an untaken class in one still counts.
set -euo pipefail
cd "$(dirname "$0")/.."
LIN=${1:-target/debug/lin}
paths=${RC_UNTAKEN_PATHS:-"stdlib/ examples/ $(ls -d crates/lin/tests/*/ | tr '\n' ' ') benchmarks/compare/raptor/lin-manually-typed docs-site/exercises/"}
# Programs with no test file of their own are BUILT (rc_insert runs before LLVM, so `--no-opt` changes nothing it
# sees): every benchmark, the compare workloads, each example project's entry point and the docs-site programs.
# (`compgen -G` lists the files a pattern matches and nothing for a pattern that matches none, so a missing
# directory neither aborts the script under `set -e` nor leaves a literal pattern in the list.)
default_progs() {
  local g
  for g in 'benchmarks/*.lin' 'benchmarks/compare/*/*.lin' 'benchmarks/compare/raptor/lin-manually-typed/src/bench*.lin' \
    'examples/*/main.lin' 'docs-site/builder/main.lin' 'docs-site/builder/gen-stdlib.lin' 'docs-site/examples/*.lin'; do
    compgen -G "$g" || true
  done | tr '\n' ' '
}
progs=${RC_UNTAKEN_PROGRAMS-"$(default_progs)"}
log=$(mktemp)
out=$(mktemp -d)
trap 'rm -rf "$log" "$out"' EXIT
# A failing test is not this gate's business: the stats lines are printed by every compilation.
# shellcheck disable=SC2086
LIN_RC_INSERT_STATS=1 "$LIN" test $paths --timeout 300 < /dev/null > "$log" 2>&1 || true
# Each program builds into its own log (in parallel), appended to the main log in order afterwards; one that fails to
# build is counted the way `lin test` reports a compile failure.
jobs=${RC_UNTAKEN_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)}
mkdir "$out/prog-log"
export LIN out
n=0
for p in $progs; do
  n=$((n + 1))
  printf '%s\0%s\0' "$n" "$p"
done | xargs -0 -r -P "$jobs" -n 2 sh -c \
  'LIN_RC_INSERT_STATS=1 "$LIN" build --no-opt "$2" -o "$out/prog-log/$1.bin" < /dev/null > "$out/prog-log/$1.log" 2>&1 || echo "FAIL (compile) $2" >> "$out/prog-log/$1.log"; rm -f "$out/prog-log/$1.bin"' sh
i=1
while [ "$i" -le "$n" ]; do
  cat "$out/prog-log/$i.log" >> "$log"
  i=$((i + 1))
done
if [ "${RC_UNTAKEN_INLINE:-1}" != 0 ]; then
  mkdir "$out/inline" "$out/inline-log"
  python3 -I scripts/extract-inline-programs.py "$out/inline" crates/lin/tests/integration.rs
  # Each build writes its own log (the stats line, and an internal compiler error if any); the exit status is
  # ignored, since a rejected program is what some of these tests check.
  export LIN out
  find "$out/inline" -name '*.lin' -print0 | xargs -0 -r -P "$jobs" -n 1 sh -c \
    'b=$(basename "$1" .lin); LIN_RC_INSERT_STATS=1 "$LIN" build --no-opt "$1" -o "$out/inline-log/$b.bin" < /dev/null > "$out/inline-log/$b.log" 2>&1; rm -f "$out/inline-log/$b.bin"; true' sh
  for f in "$out"/inline-log/*.log; do
    [ -e "$f" ] || continue
    cat "$f" >> "$log"
    if grep -q "internal compiler error" "$f"; then
      echo "INLINE ICE crates/lin/tests/integration.rs: $(basename "$f" .log)" >> "$log"
    fi
  done
fi
python3 -I - "$log" "${RC_UNTAKEN_BUDGET:-0}" <<'EOF'
import collections, re, sys
log, budget = sys.argv[1], int(sys.argv[2])
classes = taken = 0
reasons = collections.Counter()
pat = re.compile(r"\[rc-insert\] classes (\d+) taken (\d+) .*untaken: (\{.*\})")
compile_failures = []
inline_ices = []
for line in open(log, errors="replace"):
    if line.startswith("FAIL (compile)"):
        compile_failures.append(line.strip())
    if line.startswith("INLINE ICE"):
        inline_ices.append(line.strip())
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
if inline_ices:
    print("\n".join(inline_ices))
if compile_failures:
    print("\n".join(compile_failures))
    sys.exit(f"rc-untaken-check: {len(compile_failures)} corpus file(s) failed to compile, so their classes are not counted")
if untaken > budget:
    sys.exit(f"rc-untaken-check: {untaken} untaken ownership classes (allowed {budget}). Some instruction's ownership is "
             "not modelled by rc_insert, so compiling that program is an internal compiler error. "
             "Build it (or set LIN_RC_INSERT_WHY=bad) to see where, and model it in rc_insert.")
EOF
