#!/usr/bin/env bash
# Builds the tests for the simulator and the release app for iPhones, side by side.
source "$(dirname "$0")/lib.sh"

udid="$(cat "$OUT/simulator.txt")"

# Xcode 26 no longer contains the Metal compiler and GitHub's image does not always have it.
if [ -n "$(find ios/App -name '*.metal')" ] && ! xcrun --sdk iphoneos metal --version > /dev/null 2>&1; then
  run_logged metal-toolchain xcodebuild -downloadComponent MetalToolchain || {
    show_errors metal-toolchain
    die "could not install the Metal compiler"
  }
fi

common="-project ios/PCRemote.xcodeproj -scheme PCRemote COMPILER_INDEX_STORE_ENABLE=NO"

# Signed "to run locally": without any signature the simulator refuses access to the Keychain,
# which is where the app keeps its pairing keys.
# shellcheck disable=SC2086  # $common is a list of words
run_logged build-for-testing xcodebuild build-for-testing $common -configuration Debug \
  -destination "id=$udid" -derivedDataPath build/dd-sim \
  CODE_SIGN_IDENTITY=- CODE_SIGNING_REQUIRED=NO DEVELOPMENT_TEAM= & sim=$!

# Not signed at all: that happens with the user's own Apple ID when the IPA is installed.
rm -rf build/PCRemote.xcarchive
# shellcheck disable=SC2086
run_logged build-device xcodebuild archive $common -configuration Release \
  -destination generic/platform=iOS -derivedDataPath build/dd-device \
  -archivePath build/PCRemote.xcarchive \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY= DEVELOPMENT_TEAM= & device=$!

failed=""
wait "$sim" || failed="$failed build-for-testing"
wait "$device" || failed="$failed build-device"
if [ -n "$failed" ]; then
  # shellcheck disable=SC2086
  show_errors $failed
  die "build failed:$failed"
fi
