#!/usr/bin/env bash
# Builds a release Android APK (small: LTO + strip + R8 shrinking) for a
# single architecture and signs it with the local debug keystore, so it's
# small AND directly installable for sideloading/testing.
#
# Not for Play Store distribution — that needs a real release keystore, not
# the debug one. See README.md for details.
#
# Usage: scripts/android-release-signed.sh [target]
#   target: aarch64 (default) | armv7 | i686 | x86_64

set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${1:-aarch64}"
BUILD_TOOLS_VERSION="${ANDROID_BUILD_TOOLS_VERSION:-34.0.0}"
KEYSTORE="${ANDROID_DEBUG_KEYSTORE:-$HOME/.android/debug.keystore}"

OUT_DIR="src-tauri/gen/android/app/build/outputs/apk/universal/release"
UNSIGNED="$OUT_DIR/app-universal-release-unsigned.apk"
ALIGNED="$OUT_DIR/aligned.apk"
SIGNED="$OUT_DIR/gklsan_wifi_transfer-release-signed.apk"

if [ -z "${ANDROID_HOME:-}" ]; then
  echo "error: ANDROID_HOME is not set. See README.md prerequisites." >&2
  exit 1
fi

BT="$ANDROID_HOME/build-tools/$BUILD_TOOLS_VERSION"
if [ ! -d "$BT" ]; then
  echo "error: build-tools $BUILD_TOOLS_VERSION not found at $BT" >&2
  echo "Set ANDROID_BUILD_TOOLS_VERSION to an installed version (see: ls \$ANDROID_HOME/build-tools)." >&2
  exit 1
fi

if [ ! -f "$KEYSTORE" ]; then
  echo "error: debug keystore not found at $KEYSTORE" >&2
  echo "It's normally auto-created the first time you build/run an Android app." >&2
  exit 1
fi

echo "==> Building release APK for $TARGET"
npx tauri android build --apk -t "$TARGET"

echo "==> zipalign"
"$BT/zipalign" -f -p 4 "$UNSIGNED" "$ALIGNED"

echo "==> Signing with debug keystore (local testing only)"
"$BT/apksigner" sign \
  --ks "$KEYSTORE" \
  --ks-pass pass:android \
  --key-pass pass:android \
  --ks-key-alias androiddebugkey \
  --out "$SIGNED" \
  "$ALIGNED"

rm -f "$ALIGNED" "$ALIGNED.idsig"

echo "==> Verifying signature"
"$BT/apksigner" verify "$SIGNED"

echo
echo "Done: $SIGNED"
ls -lh "$SIGNED"
