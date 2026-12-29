#!/usr/bin/env bash
# Usage: compile_mac_dmg.sh [path/to/RemoteSend.app]
# Local builds may be ad hoc signed. For distribution supply a Developer ID signed
# app, REMOTESEND_SIGN_ID and optionally REMOTESEND_NOTARY_PROFILE (Keychain).
set -euo pipefail
source "$(dirname "$0")/package_helpers.sh"

[[ $# -le 1 ]] || fail 'Expected at most one .app path'
APP=${1:-"$ROOT/app/build/macos/Build/Products/Release/RemoteSend.app"}
if [[ $# -eq 0 ]]; then
  (cd "$ROOT/app" && run_flutter build macos --release)
fi

PLIST="$APP/Contents/Info.plist"
[[ -f "$PLIST" ]] || fail "Missing app metadata: $PLIST"
[[ "$(plutil -extract CFBundleIdentifier raw "$PLIST")" == "$APP_ID" ]] || fail 'Unexpected application identifier'
VERSION=$(plutil -extract CFBundleShortVersionString raw "$PLIST")
check_version "$VERSION"
codesign --verify --strict --deep "$APP"

if [[ -n "${REMOTESEND_NOTARY_PROFILE:-}" || -n "${REMOTESEND_SIGN_ID:-}" ]]; then
  [[ -n "${REMOTESEND_SIGN_ID:-}" ]] || fail 'Set REMOTESEND_SIGN_ID to sign the disk image'
  # The app (including its nested code) should be signed by the build, not
  # blindly re-signed here with --deep, which can invalidate entitlements.
  codesign -dv --verbose=4 "$APP" 2>&1 | grep '^Authority=Developer ID Application:' >/dev/null ||
    fail 'Provide a Developer ID signed application for distribution'
fi

mkdir "$STAGE/volume"
ditto "$APP" "$STAGE/volume/RemoteSend.app"
ln -s /Applications "$STAGE/volume/Applications"
DMG="$STAGE/RemoteSend-$VERSION-macos.dmg"
hdiutil create -volname RemoteSend -srcfolder "$STAGE/volume" -fs HFS+ -format UDZO -o "$DMG"
if [[ -n "${REMOTESEND_SIGN_ID:-}" ]]; then
  codesign --timestamp --sign "$REMOTESEND_SIGN_ID" "$DMG"
  codesign --verify --strict "$DMG"
fi
if [[ -n "${REMOTESEND_NOTARY_PROFILE:-}" ]]; then
  xcrun notarytool submit "$DMG" --wait --keychain-profile "$REMOTESEND_NOTARY_PROFILE"
  xcrun stapler staple "$DMG"
  xcrun stapler validate "$DMG"
fi
hdiutil verify "$DMG"
publish_artifact "$DMG"
