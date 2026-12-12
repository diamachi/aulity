#!/usr/bin/env bash
# Signs Aulity.app with a rebuild-stable TCC designated requirement and rejects bare cdhash signing.
set -euo pipefail

BUNDLE_ID="com.aulity.app"
IDENTITY="Aulity Signing"
APP_PATH="${1:-target/release/bundle/macos/Aulity.app}"

if [[ ! -d "$APP_PATH" ]]; then
  echo "error: app bundle not found at $APP_PATH" >&2
  exit 1
fi

if security find-identity -v -p codesigning 2>/dev/null | grep -Fq "\"$IDENTITY\""; then
  echo "Signing $APP_PATH with certificate '$IDENTITY'..."
  codesign --force --deep --sign "$IDENTITY" "$APP_PATH"
else
  echo "Certificate '$IDENTITY' not found; signing with identifier-only requirement..."
  codesign --force --deep --sign - \
    --identifier "$BUNDLE_ID" \
    -r="designated => identifier \"$BUNDLE_ID\"" \
    "$APP_PATH"
fi

codesign --verify --strict --verbose=2 "$APP_PATH"

DESIGNATED="$(codesign -d -r- "$APP_PATH" 2>&1)"
echo "$DESIGNATED"

if echo "$DESIGNATED" | grep -Fq "cdhash"; then
  echo "error: designated requirement uses cdhash, which breaks TCC across rebuilds" >&2
  exit 1
fi

if ! echo "$DESIGNATED" | grep -Fq "identifier \"$BUNDLE_ID\""; then
  echo "error: designated requirement is missing identifier \"$BUNDLE_ID\"" >&2
  exit 1
fi
