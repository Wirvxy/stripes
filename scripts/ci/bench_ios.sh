#!/usr/bin/env bash
# Runs the same speed tests on the old and the new iPhone code and compares them.
# BASE = commit with the old code.
source "$(dirname "$0")/lib.sh"

base="${BASE:?}"
speed=ios/Tests/SpeedTests.swift
[ -s "$speed" ] || die "missing $speed"
rm -rf build/before
git worktree prune
git worktree add --detach build/before "$base"
# The same tests on both sides, or the comparison means nothing.
cp "$speed" "build/before/$speed"

run_logged simulator bash scripts/ci/simulator.sh || { show_errors simulator; die "no simulator"; }
run_logged xcodegen bash scripts/ci/xcodegen.sh || { show_errors xcodegen; die "XcodeGen failed"; }
xcodegen="$(find "$PWD/build" -type f -path '*/bin/xcodegen' | head -1)"
(cd build/before && "$xcodegen" generate --spec ios/project.yml) > "$OUT/xcodegen-before.log" 2>&1 || die "XcodeGen failed for the old code"
udid="$(cat "$OUT/simulator.txt")"

project() { if [ "$1" = before ]; then echo build/before/ios/PCRemote.xcodeproj; else echo ios/PCRemote.xcodeproj; fi; }

# Optimised, like the app on the phone. Testability only makes the internals visible to the tests.
build() {
  run_logged "bench-build-$1" xcodebuild build-for-testing -project "$(project "$1")" -scheme PCRemote \
    -configuration Release ENABLE_TESTABILITY=YES COMPILER_INDEX_STORE_ENABLE=NO \
    -destination "id=$udid" -derivedDataPath "build/dd-bench-$1" \
    CODE_SIGN_IDENTITY=- CODE_SIGNING_REQUIRED=NO DEVELOPMENT_TEAM=
}
for side in before after; do
  build "$side" || { show_errors "bench-build-$side"; die "the $side code does not build"; }
done
run_logged simulator-boot xcrun simctl bootstatus "$udid" -b || die "the simulator did not start"

# In turns and one at a time, so that a slow moment of the shared Mac does not favour one side.
n=0
for side in before after after before before after; do
  n=$((n + 1))
  run_logged "bench-$n-$side" xcodebuild test-without-building -project "$(project "$side")" -scheme PCRemote \
    -configuration Release -destination "id=$udid" -derivedDataPath "build/dd-bench-$side" \
    -parallel-testing-enabled NO -only-testing:PCRemoteTests/SpeedTests \
    || { show_errors "bench-$n-$side"; die "speed tests failed on the $side code"; }
done
python3 scripts/ci/compare_bench.py "$OUT" | tee "$OUT/iphone-benchmark.txt"
