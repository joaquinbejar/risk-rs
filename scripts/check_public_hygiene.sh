#!/usr/bin/env bash
set -euo pipefail

# Public repository hygiene guard:
# Ensures private planning/ADR directories and local-only scratch artifacts are never
# committed or packaged into crates.
#
# Note: FeeTreatment::Adr0014 and public ADR references in rustdoc/README are valid
# public API documentation and are intentionally permitted.

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "ERROR: check_public_hygiene.sh must run inside a git work tree." >&2
    exit 1
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
cd "$REPO_ROOT"

PAT_PRIVATE_DOCS='\.''docs/'
PAT_PRIVATE_DOC='\.''doc/'
PAT_ISSUES_DIR='\.''issues/'
PAT_PRIVATE_PATH='(^|/)\.(docs|doc|issues)(/|$)'

tmp_all="$(mktemp)"
trap 'rm -f "$tmp_all"' EXIT

git ls-files -z --cached --others --exclude-standard >"$tmp_all"

status=0
scanned=0

# 1. Check tracked and untracked non-ignored paths at any depth.
while IFS= read -r -d '' f; do
    scanned=$((scanned + 1))
    if [[ "$f" =~ $PAT_PRIVATE_PATH ]]; then
        echo "ERROR: Private directory path exposed in working tree/index: $f" >&2
        status=1
    fi

    case "$f" in
        .gitignore|rules/global_rules.md|scripts/check_public_hygiene.sh)
            continue
            ;;
    esac
    if [[ ! -f "$f" ]]; then
        continue
    fi
    if grep -qE "(${PAT_PRIVATE_DOCS}|${PAT_PRIVATE_DOC}|${PAT_ISSUES_DIR})" "$f"; then
        echo "ERROR: Reference to private git-ignored directory found in working tree file $f" >&2
        grep -nE "(${PAT_PRIVATE_DOCS}|${PAT_PRIVATE_DOC}|${PAT_ISSUES_DIR})" "$f" >&2 || true
        status=1
    fi
done <"$tmp_all"

# 2. Check staged index paths and staged blob contents directly so unstaged edits
#    cannot mask staged violations.
git ls-files -z --cached >"$tmp_all"
while IFS= read -r -d '' f; do
    if [[ "$f" =~ $PAT_PRIVATE_PATH ]]; then
        echo "ERROR: Private directory path exposed in git index: $f" >&2
        status=1
    fi
done <"$tmp_all"

set +e
staged_hits="$(git grep --cached -nI -E "(${PAT_PRIVATE_DOCS}|${PAT_PRIVATE_DOC}|${PAT_ISSUES_DIR})" -- . ':!.gitignore' ':!rules/global_rules.md' ':!scripts/check_public_hygiene.sh')"
grep_rc=$?
set -e
if [[ "$grep_rc" -eq 0 ]]; then
    echo "ERROR: Reference to private git-ignored directory found in staged git index:" >&2
    printf '%s\n' "$staged_hits" >&2
    status=1
elif [[ "$grep_rc" -gt 1 ]]; then
    echo "ERROR: git grep --cached failed with exit code $grep_rc" >&2
    exit "$grep_rc"
fi

if [[ "$status" -ne 0 ]]; then
    echo "Public hygiene check FAILED." >&2
    exit 1
fi

echo "Public hygiene check passed (${scanned} working-tree files + staged index scanned)."
