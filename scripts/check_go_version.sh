#!/usr/bin/env bash
set -euo pipefail

# Release check (needs network): the Go module version documented in README.md must exist as a
# remote tag. The module lives in a subdirectory, so its tags carry the `risk-go/` prefix.
#
# Usage: scripts/check_go_version.sh [remote-url]

cd "$(dirname "${BASH_SOURCE[0]}")/.."

MODULE="$(awk '$1 == "module" { print $2; exit }' risk-go/go.mod)"
REMOTE="${1:-https://${MODULE%/risk-go}.git}"

versions="$(grep -oE "${MODULE}@v[0-9][0-9A-Za-z.+-]*" README.md | sed 's/.*@//' | sort -u || true)"
if [[ -z "$versions" ]]; then
    echo "ERROR: README.md documents no version of ${MODULE}" >&2
    exit 1
fi

status=0
while IFS= read -r version; do
    tag="refs/tags/risk-go/${version}"
    if ! found="$(git ls-remote --tags "$REMOTE" "$tag")"; then
        echo "ERROR: cannot read the tags of ${REMOTE}" >&2
        exit 1
    fi
    if [[ -n "$found" ]]; then
        echo "OK: ${version} is published as ${tag}"
    else
        echo "ERROR: README.md documents ${version}, but ${tag} does not exist in ${REMOTE}" >&2
        status=1
    fi
done <<<"$versions"
exit "$status"
