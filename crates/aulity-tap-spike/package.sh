#!/usr/bin/env bash
# Packages the spike as an .app so macOS attributes audio-capture permission to it, and signs
# with an explicit identifier requirement so rebuilds keep their TCC grants.
set -euo pipefail

CRATE_DIR="$(cd "$(dirname "$0")" && pwd)"
WORKSPACE="$(cd "$CRATE_DIR/../.." && pwd)"
APP_DIR="$WORKSPACE/target/tap-spike/AulityTapSpike.app"

cargo build -p aulity-tap-spike

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS"
cp "$WORKSPACE/target/debug/aulity-tap-spike" "$APP_DIR/Contents/MacOS/AulityTapSpike"
cp "$CRATE_DIR/app/Info.plist" "$APP_DIR/Contents/Info.plist"

codesign --force --sign - --identifier com.aulity.tapspike \
  -r='designated => identifier "com.aulity.tapspike"' "$APP_DIR"

echo "--- designated requirement (must not be a bare cdhash) ---"
codesign -d -r- "$APP_DIR" 2>&1 | grep designated
echo "--- app ---"
echo "$APP_DIR"
