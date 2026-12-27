# Shared helpers, sourced by the other scripts. macOS ships bash 3.2, so keep to old syntax.
set -euo pipefail

OUT="${OUT:-$PWD/build/ci}"
mkdir -p "$OUT"

die() {
  echo "::error::$*"
  exit 1
}

# run_logged NAME COMMAND...   Sends all output to $OUT/NAME.log and reports the time taken.
run_logged() {
  local name="$1" start=$SECONDS status=0
  shift
  "$@" > "$OUT/$name.log" 2>&1 || status=$?
  echo "$name: exit $status after $((SECONDS - start)) s"
  return "$status"
}

# show_errors NAME...   Prints what went wrong last, where it is easy to find.
show_errors() {
  local name
  for name in "$@"; do
    echo
    echo "==================== errors in $name ===================="
    python3 scripts/ci/show_errors.py "$OUT/$name.log" || true
  done
}
