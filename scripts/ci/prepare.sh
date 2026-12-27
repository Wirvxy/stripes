#!/usr/bin/env bash
# Everything the builds and tests need, side by side because Mac time is expensive.
source "$(dirname "$0")/lib.sh"

xcodebuild -version
run_logged simulator bash scripts/ci/simulator.sh & simulator=$!
run_logged xcodegen bash scripts/ci/xcodegen.sh & xcodegen=$!
run_logged mockhost-build bash scripts/ci/mockhost.sh & mockhost=$!

failed=""
wait "$simulator" || failed="$failed simulator"
wait "$xcodegen" || failed="$failed xcodegen"
wait "$mockhost" || failed="$failed mockhost-build"
if [ -n "$failed" ]; then
  # shellcheck disable=SC2086  # a list of names
  show_errors $failed
  die "preparation failed:$failed"
fi
cat "$OUT/simulator.log"
