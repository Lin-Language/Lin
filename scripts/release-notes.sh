#!/usr/bin/env bash
# Print the GitHub release notes of one version: its section of CHANGELOG.md, without the heading.
#
#   scripts/release-notes.sh <version> [<changelog>]     e.g. scripts/release-notes.sh 2.0.3
#
# Fails when the version has no section or an empty one, so run it before creating the tag.

set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then echo "usage: $0 <version> [<changelog>]" >&2; exit 2; fi
version="${1#v}"
changelog="${2:-CHANGELOG.md}"
# GitHub rejects a release body over 125000 characters.
max=120000

notes=$(awk -v heading="## [$version]" '
  index($0, "## [") == 1 { inside = index($0, heading) == 1; next }
  inside { print }
' "$changelog")

if [ -z "${notes//[[:space:]]/}" ]; then
  echo "error: $changelog has no entries for $version" >&2
  exit 1
fi

if [ "${#notes}" -gt "$max" ]; then
  notes="${notes:0:$max}"
  notes="${notes%$'\n'*}

The full list is in [CHANGELOG.md](https://github.com/Lin-Language/Lin/blob/v$version/CHANGELOG.md)."
fi
printf '%s\n' "$notes" | sed '/./,$!d'
