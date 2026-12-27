#!/usr/bin/env bash
# Picks an iPhone simulator, starts it, and leaves its UDID in $OUT/simulator.txt.
source "$(dirname "$0")/lib.sh"

sdk="$(xcrun --sdk iphonesimulator --show-sdk-version)"
xcrun simctl list devices available -j > "$OUT/devices.json"
python3 scripts/ci/pick_simulator.py "$sdk" < "$OUT/devices.json" > "$OUT/simulator.txt"
xcrun simctl boot "$(cat "$OUT/simulator.txt")"
