#!/usr/bin/env bash
# Builds the Rust half of the Android app and puts the three libraries where Gradle looks for them.
# Runs in Git Bash on Windows, on Linux and on a Mac.
#
#   scripts/android/build_core.sh [arm64-v8a] [armeabi-v7a] [x86_64]     all three without arguments
#
# ANDROID_HOME   the SDK, otherwise ~/android-sdk
# JOBS           how many files to compile at once, otherwise 2
set -euo pipefail

cd "$(dirname "$0")/../.."
root=$(pwd -W 2>/dev/null || pwd)
sdk=${ANDROID_HOME:-$HOME/android-sdk}
ndk=$sdk/ndk/28.2.13676358
api=26

case $(uname -s) in
  Linux) host=linux-x86_64 exe= ;;
  Darwin) host=darwin-x86_64 exe= ;;
  *) host=windows-x86_64 exe=.exe; ndk=$(cygpath -m "$ndk") ;;
esac
bin=$ndk/toolchains/llvm/prebuilt/$host/bin
[ -f "$bin/clang$exe" ] || { echo "No NDK at $ndk" >&2; exit 1; }

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/build/target-android}
# On Windows this is usually set for the PC program.
unset RUSTFLAGS

# As the compiler writes them. The library must not tell the folders of whoever built it.
cargo_home=${CARGO_HOME:-$HOME/.cargo} here=$root
if [ -n "$exe" ]; then cargo_home=$(cygpath -w "$cargo_home") here=$(cygpath -w "$root"); fi

functions=$(sed -n 's/^ *external fun \([A-Za-z]*\).*/Java_app_stripes_Native_\1/p' android/app/src/main/java/app/stripes/Native.kt | sort)

for abi in "${@:-arm64-v8a armeabi-v7a x86_64}"; do for abi in $abi; do
  case $abi in
    arm64-v8a) triple=aarch64-linux-android clang=aarch64-linux-android$api ;;
    armeabi-v7a) triple=armv7-linux-androideabi clang=armv7a-linux-androideabi$api ;;
    x86_64) triple=x86_64-linux-android clang=x86_64-linux-android$api ;;
    *) echo "Unknown kind of phone: $abi" >&2; exit 1 ;;
  esac
  name=${triple//-/_}
  upper=$(echo "$name" | tr a-z A-Z)
  export "CC_$name=$bin/clang$exe" "AR_$name=$bin/llvm-ar$exe" "CFLAGS_$name=--target=$clang"
  export "CARGO_TARGET_${upper}_LINKER=$bin/clang$exe"
  # Phones with 16 KB memory pages refuse libraries that are laid out for 4 KB.
  # Cargo wants the flags in this form so that folders may have spaces in their names.
  CARGO_ENCODED_RUSTFLAGS=$(printf '%s\x1f' "-Clink-arg=--target=$clang" -Clink-arg=-Wl,-z,max-page-size=16384 \
    -Clink-arg=-Wl,--no-undefined "--remap-path-prefix=$cargo_home=cargo")--remap-path-prefix=$here=stripes
  export CARGO_ENCODED_RUSTFLAGS

  cargo build --locked --release --lib --manifest-path android/core/Cargo.toml --target "$triple" -j "${JOBS:-2}"

  built=$CARGO_TARGET_DIR/$triple/release/libstripes_core.so
  # A name that is missing here would only show as a crash on the phone.
  missing=$(comm -23 <(echo "$functions") <("$bin/llvm-nm$exe" -D --defined-only "$built" | tr -d '\r' | awk '{ print $3 }' | sort))
  [ -z "$missing" ] || { echo "Not in the library: $missing" >&2; exit 1; }

  out=android/app/src/main/jniLibs/$abi
  mkdir -p "$out"
  # The full one stays in CARGO_TARGET_DIR; it turns the addresses of a crash report into lines.
  "$bin/llvm-strip$exe" --strip-unneeded -o "$out/libstripes_core.so.new" "$built"
  mv -f "$out/libstripes_core.so.new" "$out/libstripes_core.so"
  echo "$abi: $(($(wc -c < "$out/libstripes_core.so") / 1024)) KB"
done; done
