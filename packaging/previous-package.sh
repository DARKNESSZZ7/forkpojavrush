#!/usr/bin/env bash
# Downloads the full package of the build before this one, so `vpk pack` also makes a delta package.
#   packaging/previous-package.sh <version> <channel> <folder> [vpk directive, for example "[win]"]
# PREVIOUS_RELEASES is the repo whose GitHub releases hold it; without it, nothing happens. A
# nightly build updates from the last nightly, whose feed is the pre-release `nightly` (docs/release.md).
set -euo pipefail
version=$1 channel=$2 out=$3
repo=${PREVIOUS_RELEASES:-}
[ -n "$repo" ] || exit 0
source=(github --repoUrl "$repo")
[[ $version != *-nightly.* ]] || source=(http --url "$repo/releases/download/nightly")
vpk "${@:4}" download "${source[@]}" --channel "$channel" --outputDir "$out" \
  || echo "no earlier build in $repo: no delta package"
