#!/usr/bin/env bash
# Checks the release app and packs it as build/ipa/PCRemote.ipa, with a placeholder signature.
source "$(dirname "$0")/lib.sh"

app=build/PCRemote.xcarchive/Products/Applications/PCRemote.app
plist="$app/Info.plist"
bin="$app/PCRemote"

[ -f "$plist" ] || die "the build has no Info.plist"
[ -f "$bin" ] || die "the build has no executable"

archs="$(lipo -archs "$bin" | xargs)"
[ "$archs" = arm64 ] || die "the executable is for '$archs', not arm64"
grep -Eq 'platform (IOS|2)$' <<< "$(vtool -show-build "$bin")" || die "the executable is not built for iPhones"

key() { plutil -extract "$1" raw -o - "$plist" 2>/dev/null || true; }
[ "$(key CFBundleIdentifier)" = app.pcremote.client ] || die "wrong bundle id: '$(key CFBundleIdentifier)'"
[ "$(key CFBundleExecutable)" = PCRemote ] || die "wrong executable name: '$(key CFBundleExecutable)'"
[ "$(key CFBundlePackageType)" = APPL ] || die "wrong package type: '$(key CFBundlePackageType)'"
for k in CFBundleName CFBundleShortVersionString CFBundleVersion MinimumOSVersion UIDeviceFamily \
  NSCameraUsageDescription NSLocalNetworkUsageDescription; do
  [ -n "$(key "$k")" ] || die "Info.plist has no $k"
done
# An unexpanded $(BUILD_SETTING) makes the app impossible to install.
# shellcheck disable=SC2016  # a literal $(
if plutil -convert xml1 -o - "$plist" | grep -F '$('; then die "Info.plist has unexpanded settings"; fi

[ -s "$app/Assets.car" ] || die "the app icon was not compiled: no Assets.car"
[ -n "$(key CFBundleIcons.CFBundlePrimaryIcon.CFBundleIconName)" ] || die "Info.plist has no CFBundleIcons entry"
if [ -n "$(find ios/App -name '*.metal')" ] && [ ! -s "$app/default.metallib" ]; then
  die "the shaders were not compiled: no default.metallib"
fi

# A leftover signature confuses the tools that sign the app at install time.
if codesign -d "$bin" 2>/dev/null; then codesign --remove-signature "$bin"; fi
if codesign -d "$bin" 2>/dev/null; then die "the executable is still signed"; fi
left="$(find "$app" -name _CodeSignature -o -name embedded.mobileprovision -o -name '*.xctest' -o -name '*.pcrv')"
[ -z "$left" ] || die "files that do not belong in the app: $left"

rm -rf build/ipa build/payload
mkdir -p build/ipa build/payload/Payload
cp -R "$app" build/payload/Payload/
# A placeholder signature without an identity. Signing tools such as Feather replace it, and some of
# them cannot handle a program that has none.
signed="build/payload/Payload/$(basename "$app")"
codesign --force --sign - --timestamp=none "$signed"
codesign --verify --strict "$signed" || die "the placeholder signature is not valid"
grep -q LC_CODE_SIGNATURE <<< "$(otool -l "$signed/PCRemote")" || die "the executable has no signature"
(cd build/payload && zip -qry ../ipa/PCRemote.ipa Payload)
unzip -tq build/ipa/PCRemote.ipa
unzip -l build/ipa/PCRemote.ipa > "$OUT/ipa-contents.txt"
grep -q ' Payload/PCRemote.app/PCRemote$' "$OUT/ipa-contents.txt" || die "the IPA has the wrong layout"

{
  echo "### PCRemote.ipa"
  echo "Version $(key CFBundleShortVersionString) ($(key CFBundleVersion)), iOS $(key MinimumOSVersion) or later, $archs, placeholder signature."
  echo
  echo "SHA-256 \`$(shasum -a 256 build/ipa/PCRemote.ipa | cut -d' ' -f1)\`"
} | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
