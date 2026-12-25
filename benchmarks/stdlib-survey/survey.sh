#!/bin/bash
# Times single std functions in Lin against hand loops and Go: generates the programs, builds them,
# runs each on one core and lists the outliers.
#
#   survey.sh <work dir> <core> [path to lin]
#
# Appends to <work dir>/results.tsv; `check.py <work dir>` compares the answers with Go's.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$(mkdir -p "$1" && cd "$1" && pwd)
core=$2
lin=$(realpath "${3:-$here/../../target/release/lin}")
export LIN_BUILD_CACHE=0
python3 -B "$here/emit.py" "$work"
mkdir -p "$work/bin"
for source in "$work"/prog/*.lin; do
  name=$(basename "$source" .lin)
  timeout 60 "$lin" build "$source" -o "$work/bin/$name" > "$work/bin/$name.log" 2>&1 || echo "FAILED to build $name, see $work/bin/$name.log"
done
for dir in "$work"/prog/go/*/; do
  name=go-$(basename "$dir")
  (cd "$dir" && timeout 120 go build -o "$work/bin/$name" main.go) || echo "FAILED to build $name"
done
python3 -B "$here/run.py" "$work" "$core" $(cd "$work/bin" && ls | grep -v '\.log$')
python3 -B "$here/analyse.py" "$work"
