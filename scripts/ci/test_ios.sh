#!/usr/bin/env bash
# Runs the unit and UI tests on the simulator, streaming from the mock PC.
source "$(dirname "$0")/lib.sh"

udid="$(cat "$OUT/simulator.txt")"
clip=ios/Tests/Fixtures/pattern_h264.pcrv
port="${PORT:-47800}"
key="$(openssl rand -hex 32)" # only for this run
[ -s "$clip" ] || die "missing test clip $clip"

pids=""
# shellcheck disable=SC2329  # used by the trap
cleanup() {
  # shellcheck disable=SC2086
  [ -z "$pids" ] || kill $pids 2>/dev/null || true
}
trap cleanup EXIT

build/mockhost --clip "$clip" --psk "$key" --port "$port" --log "$OUT/input.log" > "$OUT/mockhost.log" 2>&1 &
mock=$!
pids="$mock"
for _ in $(seq 50); do
  if grep -q "^mock host on" "$OUT/mockhost.log"; then break; fi
  kill -0 "$mock" 2>/dev/null || break
  sleep 0.2
done
grep "^mock host on" "$OUT/mockhost.log" || { cat "$OUT/mockhost.log"; die "the mock PC did not start"; }

run_logged simulator-boot xcrun simctl bootstatus "$udid" -b || { show_errors simulator-boot; die "the simulator did not start"; }

# Pictures of the run, to see from Windows what the app looked like.
mkdir -p "$OUT/screenshots"
(
  n=100
  while sleep 4; do
    n=$((n + 1))
    xcrun simctl io "$udid" screenshot --type=jpeg "$OUT/screenshots/$n.jpg" > /dev/null 2>&1 || true
  done
) &
pids="$pids $!"

# xcodebuild hands TEST_RUNNER_X to the test process as X.
export TEST_RUNNER_PCR_PAIR="PCR1:MOCK:$port:$key:127.0.0.1"
rm -rf "$OUT/tests.xcresult"
tests=0
run_logged tests xcodebuild test-without-building \
  -project ios/PCRemote.xcodeproj -scheme PCRemote \
  -destination "id=$udid" -derivedDataPath build/dd-sim \
  -resultBundlePath "$OUT/tests.xcresult" \
  -parallel-testing-enabled NO \
  -test-timeouts-enabled YES -maximum-test-execution-time-allowance 180 || tests=$?

grep -E "Executed [0-9]+ tests?|Test Case .* skipped" "$OUT/tests.log" || true
kill -0 "$mock" 2>/dev/null || { cat "$OUT/mockhost.log"; die "the mock PC stopped during the tests"; }

input=0
bash scripts/ci/check_input_log.sh "$OUT/input.log" || input=$?
if [ "$tests" != 0 ]; then
  show_errors tests
  die "tests failed"
fi
grep -Eq "Executed [1-9][0-9]* tests?" "$OUT/tests.log" || die "xcodebuild ran no tests"
exit "$input"
