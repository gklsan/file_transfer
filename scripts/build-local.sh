#!/usr/bin/env bash
# Build every installer format THIS host OS supports, plus the Android APK
# if the Android SDK is configured, and collect them all into dist/.
#
# A single machine CANNOT cross-build other OSes' installers (macOS host ->
# dmg/app only, Windows -> msi/exe only, Linux -> deb/rpm/AppImage only).
# For macOS + Windows + Android in one shot, use CI: npm run dist:ci
set -euo pipefail
cd "$(dirname "$0")/.."

DIST="dist"
BUNDLE="src-tauri/target/release/bundle"

echo "==> Building desktop installers for host ($(uname -s))"
npx tauri build

mkdir -p "$DIST"

echo "==> Collecting desktop installers into $DIST/"
find "$BUNDLE" -type d -name '*.app' -exec cp -R {} "$DIST"/ \; 2>/dev/null || true
find "$BUNDLE" -type f \
  \( -name '*.dmg' -o -name '*.msi' -o -name '*.exe' \
     -o -name '*.deb' -o -name '*.rpm' -o -name '*.AppImage' \) \
  -exec cp {} "$DIST"/ \; 2>/dev/null || true

# Android is optional — only attempt it when the SDK is available.
if [ -n "${ANDROID_HOME:-}" ]; then
  echo "==> Building signed Android APK"
  if bash scripts/android-release-signed.sh; then
    find src-tauri/gen/android/app/build/outputs/apk -name '*-release-signed.apk' \
      -exec cp {} "$DIST"/ \; 2>/dev/null || true
  else
    echo "warning: Android build failed; skipping (desktop installers are ready)" >&2
  fi
else
  echo "==> Skipping Android (ANDROID_HOME not set)"
fi

echo
echo "Done. Installers in $DIST/:"
ls -lh "$DIST"