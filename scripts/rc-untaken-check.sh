#!/usr/bin/env bash
# Fails if `rc_insert` leaves ANY ownership class to the lowerer's hand-placed RC ("untaken") over the
# test corpus.
#
# Since ADR-126's flip the lowerer's RC is stripped after `rc_insert` runs, so an untaken class is a
# leak or a double free waiting to happen rather than a missed optimisation. This is the gate that
# stops one creeping back in: a new conversion, intrinsic or instruction whose ownership `rc_insert`
# does not model shows up here as a non-zero count, named by its reason.
#
# Usage: scripts/rc-untaken-check.sh [path/to/lin]        (default target/debug/lin)
#   RC_UNTAKEN_PATHS=...   `lin test` paths to measure (default: the corpus CI runs with LIN_VERIFY_RC)
#   RC_UNTAKEN_BUDGET=n    allow up to n untaken classes (for bisecting locally; CI leaves it at 0)
# Find the offenders with `LIN_RC_INSERT_WHY=1 lin test <path>` (`[rc-why]` / `[rc-bad]` lines).
set -euo pipefail
cd "$(dirname "$0")/.."
LIN=${1:-target/debug/lin}
paths=${RC_UNTAKEN_PATHS:-"stdlib/ examples/ $(ls -d crates/lin/tests/*/ | tr '\n' ' ') benchmarks/compare/raptor/lin-manually-typed"}
log=$(mktemp)
trap 'rm -f "$log"' EXIT
# A failing test is not this gate's business: the stats lines are printed by every compilation.
# shellcheck disable=SC2086
LIN_RC_INSERT_STATS=1 "$LIN" test $paths --timeout 300 < /dev/null > "$log" 2>&1 || true
python3 -I - "$log" "${RC_UNTAKEN_BUDGET:-0}" <<'EOF'
import collections, re, sys
log, budget = sys.argv[1], int(sys.argv[2])
classes = taken = 0
reasons = collections.Counter()
pat = re.compile(r"\[rc-insert\] classes (\d+) taken (\d+) .*untaken: (\{.*\})")
for line in open(log, errors="replace"):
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
if untaken > budget:
    sys.exit(f"rc-untaken-check: {untaken} untaken ownership classes (allowed {budget}). Some instruction's ownership is "
             "not modelled by rc_insert, so the value is left unmanaged now that the lowerer's RC is stripped. "
             "Find it with LIN_RC_INSERT_WHY=1 and model it, or give the lowerer its RC back for that class.")
EOF
