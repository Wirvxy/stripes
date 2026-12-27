#!/usr/bin/env bash
# Builds the stand-in for the PC, unless the cache already restored it.
source "$(dirname "$0")/lib.sh"

if [ -x build/mockhost ]; then
  echo "using the cached build"
  exit 0
fi
command -v cargo > /dev/null || PATH="/opt/homebrew/opt/rustup/bin:$PATH"
# A debug build compiles much faster and is quick enough to stream a clip.
cargo build --locked -p mockhost --bin mockhost
cp "${CARGO_TARGET_DIR:-target}/debug/mockhost" build/mockhost
