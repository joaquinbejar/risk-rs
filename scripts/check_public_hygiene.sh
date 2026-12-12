#!/usr/bin/env bash
set -euo pipefail

# Public repository hygiene guard:
# Ensures private planning/ADR directories and local-only scratch artifacts are never
# committed or packaged into crates.
#
# Note: FeeTreatment::Adr0014 and public ADR references in rustdoc/README are valid
# public API documentation and are intentionally permitted.

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

PAT_PRIVATE_DOCS='\.''docs/'
PAT_PRIVATE_DOC='\.''doc/'
PAT_ISSUES_DIR='\.''issues/'

status=0

# Check git-tracked and untracked non-ignored files using git ls-files.
mapfile_or_array=()
while IFS= read -r -d '' f; do
    mapfile_or_array+=("$f")
done < <(git ls-files -z --cached --others --exclude-standard)

for f in "${mapfile_or_array[@]}"; do
    # Never allow private directories or scratch files into git index/untracked workspace.
    if [[ "$f" =~ ^\.docs/ || "$f" =~ ^\.doc/ || "$f" =~ ^\.issues/ ]]; then
        echo "ERROR: Private directory path exposed in working tree/index: $f" >&2
        status=1
    fi
done

# Allowlist files that legitimately mention ignored local directory paths.
for f in "${mapfile_or_array[@]}"; do
    case "$f" in
        .gitignore|rules/global_rules.md|scripts/check_public_hygiene.sh)
            continue
            ;;
    esac
    if [[ ! -f "$f" ]]; then
        continue
    fi
    if grep -qE "(${PAT_PRIVATE_DOCS}|${PAT_PRIVATE_DOC}|${PAT_ISSUES_DIR})" "$f"; then
        echo "ERROR: Reference to private git-ignored directory found in $f" >&2
        grep -nE "(${PAT_PRIVATE_DOCS}|${PAT_PRIVATE_DOC}|${PAT_ISSUES_DIR})" "$f" >&2 || true
        status=1
    fi
done

if [[ "$status" -ne 0 ]]; then
    echo "Public hygiene check FAILED." >&2
    exit 1
fi

echo "Public hygiene check passed (${#mapfile_or_array[@]} tracked/unignored files scanned)."
