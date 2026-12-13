#!/usr/bin/env bash
# The version numbers the release workflows stamp, in one place. Run from inside the repository.
#
#   scripts/release-versions.sh lin  [<commit>]   Lin's version: [workspace.package].version of
#                                                 Cargo.toml at <commit> (default HEAD)
#   scripts/release-versions.sh vsix [<commit>]   the VS Code extension's version for a VSIX built
#                                                 from <commit>: see below
#
# VSIX version = <major>.<minor> of editors/vscode/package.json at <commit> (the extension's own
# version, independent of Lin's; bumped by hand) + "." + git rev-list --count <commit>. The commit
# count keeps every publish monotonic along master. The extension's version starts at 2.1: the
# Marketplace already has 0.3.x, 1.x and 2.0.0 from when the VSIX carried Lin's version, so commits
# from before then (package.json < 2.1, e.g. the v2.0.0 tag) are stamped 2.1.<count>, which is
# below every 2.1.x published since. Needs full history (fetch-depth: 0) for the count.
#
# Reads <commit>'s files from git, not the work tree, so it can be run from a newer checkout
# against an older tag (release-attach.yml). Used by release.yml, release-stable.yml,
# release-attach.yml, build-binaries.yml and vscode-extension.yml.

set -euo pipefail

usage() { echo "usage: $0 lin|vsix [<commit>]" >&2; exit 2; }
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then usage; fi
what="$1"
commit="${2:-HEAD}"

semver() { grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; }

case "$what" in
  lin)
    # The first `version = "..."` line in Cargo.toml is [workspace.package].version.
    v=$(git show "$commit:Cargo.toml" | grep -m1 '^version = ' | sed -E 's/.*"([^"]+)".*/\1/')
    printf '%s' "$v" | semver || { echo "unexpected workspace version '$v' at $commit" >&2; exit 1; }
    echo "$v"
    ;;
  vsix)
    ext=$(git show "$commit:editors/vscode/package.json" | sed -nE 's/^  "version": "([^"]+)".*/\1/p' | head -n1)
    printf '%s' "$ext" | semver || { echo "unexpected extension version '$ext' at $commit" >&2; exit 1; }
    mm="${ext%.*}"
    if [ "$(printf '%s\n%s\n' "$mm" 2.1 | sort -V | head -n1)" != "2.1" ]; then
      mm=2.1   # predates the extension's own versioning (see above)
    fi
    echo "$mm.$(git rev-list --count "$commit")"
    ;;
  *) usage ;;
esac
