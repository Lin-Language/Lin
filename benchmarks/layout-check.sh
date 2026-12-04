#!/usr/bin/env bash
# Layout-sensitivity check (issue #321): is a benchmark's time a property of the program, or of
# where the linker happened to put it? Builds the program once, then re-links it with 0..112 bytes
# of dead padding placed before the runtime and reports the best-of-N wall ms at each shift.
# Linux-only (GNU ld/cc, ELF). A spread much larger than run-to-run noise means a layout artifact, not a real regression.
#
#   benchmarks/layout-check.sh <lin-binary> <src.lin>      (needs target/release/liblin_runtime.a)
set -uo pipefail
LIN="$(readlink -f "$1")"; SRC="$(readlink -f "$2")"; RUNS="${RUNS:-7}"
cd "$(dirname "$0")/.."
R="$PWD/target/release/liblin_runtime.a"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
mkdir "$W/bin"
printf '#!/bin/bash\ncp "$1" %s/prog.o\nexec /usr/bin/cc "$@"\n' "$W" > "$W/bin/cc"; chmod +x "$W/bin/cc"
LIN_LINKER=system PATH="$W/bin:$PATH" "$LIN" build "$SRC" -o "$W/prog0" >/dev/null || exit 1
[[ -f "$W/prog.o" ]] || { echo "layout-check: no object captured (is cc the linker?)" >&2; exit 1; }
for n in 0 16 32 48 64 80 96 112; do
  printf '.section .text.unlikely.pad,"ax"\n.globl padsym\npadsym:\n.skip %d\n.section .note.GNU-stack,"",@progbits\n' $((n + 1)) > "$W/pad.s"
  cc -c "$W/pad.s" -o "$W/pad.o"
  cc "$W/prog.o" "$W/pad.o" -o "$W/prog" "$R" -lm -Wl,--gc-sections -Wl,-u,padsym 2>/dev/null || exit 1
  best=999999
  for ((i = 0; i < RUNS; i++)); do
    s=$EPOCHREALTIME; "$W/prog" >/dev/null 2>&1; e=$EPOCHREALTIME
    ms=$(( (${e/./} - ${s/./}) / 1000 )); (( ms < best )) && best=$ms
  done
  printf 'pad+%-3d %d ms\n' "$n" "$best"
done
