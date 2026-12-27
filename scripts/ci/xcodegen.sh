#!/usr/bin/env bash
# Fetches a fixed XcodeGen release, checks it, and writes ios/PCRemote.xcodeproj.
source "$(dirname "$0")/lib.sh"

version=2.49.1
sha256=85a9fc411a8d0c1679093b9cd56f6cc4d6b360758eb8a0819cc730e10730f63b
dir="$PWD/build/xcodegen-$version"

if [ ! -d "$dir" ]; then
  zip="$OUT/xcodegen.zip"
  curl -fsSL --retry 3 -o "$zip" \
    "https://github.com/yonaskolb/XcodeGen/releases/download/$version/xcodegen.zip"
  echo "$sha256  $zip" | shasum -a 256 -c -
  mkdir -p "$dir"
  unzip -q "$zip" -d "$dir"
  rm "$zip"
fi
bin="$(find "$dir" -type f -path '*/bin/xcodegen')"
[ -n "$bin" ] || die "xcodegen is not in the downloaded release"
"$bin" generate --spec ios/project.yml
[ -d ios/PCRemote.xcodeproj ] || die "XcodeGen did not write ios/PCRemote.xcodeproj"
