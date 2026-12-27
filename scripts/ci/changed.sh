#!/usr/bin/env bash
# Decides which jobs are needed, so a change to the PC host does not pay for a Mac.
#
# Compares with the last commit on this branch whose run succeeded, not with the previous push:
# otherwise a broken app would look fine after an unrelated push, and a cancelled run would never
# be made up for. With no such commit, or a manual start, everything runs.
source "$(dirname "$0")/lib.sh"

base=""
if [ "${EVENT:-}" != "workflow_dispatch" ]; then
  base="${BASE-$(gh api -X GET "repos/$REPO/actions/workflows/ios.yml/runs" -f branch="$BRANCH" \
    -f status=success -F per_page=1 --jq '.workflow_runs[0].head_sha // empty' || true)}"
fi

if [ -n "$base" ] && git cat-file -e "$base^{commit}" 2>/dev/null; then
  files="$(git diff --name-only "$base" HEAD | grep -v '\.md$' || true)"
  echo "Changed since $base:"
  echo "$files"
else
  files=""
  base=""
  echo "Nothing to compare with: running every job."
fi

needs() { # needs JOB REGEX
  local run=false
  if [ -z "$base" ] || grep -Eq "$2" <<< "$files"; then run=true; fi
  echo "$1=$run" | tee -a "${GITHUB_OUTPUT:-/dev/null}"
}

ci='scripts/ci/|\.github/workflows/ios\.yml$'
needs protocol "^(crates/(proto|mockhost)/|Cargo\.|\.cargo/|$ci)"
needs host "^(crates/|assets/|Cargo\.|\.cargo/|\.github/workflows/ios\.yml$)"
needs ios "^(ios/|assets/|crates/(proto|mockhost)/|$ci)"
