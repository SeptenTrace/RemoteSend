#!/usr/bin/env bash
# Usage: compile_android_apk.sh [path/to/signed-release.apk]
# For a fresh build, configure the ignored app/android/key.properties with
# storeFile, storePassword, keyAlias and keyPassword. Keep the release keystore
# outside the repository. For reproducible F-Droid builds use the pinned SDKs.
set -euo pipefail
source "$(dirname "$0")/package_helpers.sh"

[[ $# -le 1 ]] || fail 'Expected at most one APK path'
SDK=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}
[[ -n "$SDK" ]] || fail 'Set ANDROID_HOME or ANDROID_SDK_ROOT'
TOOLS="$SDK/build-tools/${REMOTESEND_BUILD_TOOLS:-36.0.0}"
[[ -x "$TOOLS/apksigner" && -x "$TOOLS/aapt" && -x "$TOOLS/zipalign" ]] || fail "Missing Android build tools in $TOOLS"
APK=${1:-"$ROOT/app/build/app/outputs/flutter-apk/app-release.apk"}
if [[ $# -eq 0 ]]; then
  [[ -s "$ROOT/app/android/key.properties" ]] || fail 'Configure app/android/key.properties for release signing'
  TARGETS=${REMOTESEND_ANDROID_TARGETS:-android-arm,android-arm64,android-x64}
  (cd "$ROOT/app" && run_flutter build apk --release --target-platform="$TARGETS")
fi

# Verify the very copy that will ship, even when another build starts in parallel.
cp "$APK" "$STAGE/release.apk"
APK="$STAGE/release.apk"
"$TOOLS/zipalign" -c -P 16 4 "$APK" || fail 'APK alignment check failed for 16 KiB pages'
"$TOOLS/apksigner" verify --verbose --print-certs "$APK" > "$STAGE/signing.txt"
grep -q '^Signer #1 certificate DN:' "$STAGE/signing.txt" || fail 'Missing release signer'
if grep -qi 'CN=Android Debug' "$STAGE/signing.txt"; then
  fail 'Refusing to distribute an APK signed with an Android debug key'
fi
grep '^Signer #[0-9]* certificate SHA-256 digest:' "$STAGE/signing.txt"
"$TOOLS/aapt" dump badging "$APK" > "$STAGE/badging.txt"
grep -Fq "package: name='$APP_ID' " "$STAGE/badging.txt" || fail 'Unexpected application ID'
if grep -q '^application-debuggable' "$STAGE/badging.txt"; then
  fail 'Refusing to distribute a debuggable build'
fi
VERSION=$(sed -n "s/^package: .*versionName='\([^']*\)'.*/\1/p" "$STAGE/badging.txt")
check_version "$VERSION"
# Android considers even one plugin .so as evidence of ABI support. Make
# sure every advertised CPU also has the Flutter engine, Dart AOT and Rust.
unzip -Z1 "$APK" > "$STAGE/entries.txt"
ABIS=$(sed -n "s/^native-code: //p" "$STAGE/badging.txt" | tr -d "'")
[[ -n "$ABIS" ]] || fail 'Missing native libraries'
ARCH=
for abi in $ABIS; do
  case "$abi" in
    arm64-v8a) label=arm64 ;;
    armeabi-v7a) label=arm ;;
    x86_64) label=x64 ;;
    *) fail "Unknown native ABI: $abi" ;;
  esac
  for lib in libapp libflutter librust_lib_localsend_app; do
    grep -Fxq "lib/$abi/$lib.so" "$STAGE/entries.txt" || fail "Missing $lib for $abi"
  done
  ARCH=${ARCH:+$ARCH-}$label
done
case "$ARCH" in
  *-*-*) ARCH=universal ;;
esac
OUT="$STAGE/RemoteSend-$VERSION-android-$ARCH.apk"
mv "$APK" "$OUT"
publish_artifact "$OUT"
