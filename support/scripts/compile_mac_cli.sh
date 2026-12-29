#!/usr/bin/env bash
# Usage: compile_mac_cli.sh [all|arm64|x64]
# Install the desired targets with rustup target add aarch64-apple-darwin
# x86_64-apple-darwin. An optional Developer ID and Keychain notary profile are
# supplied with REMOTESEND_SIGN_ID and REMOTESEND_NOTARY_PROFILE.
set -euo pipefail
source "$(dirname "$0")/package_helpers.sh"

cd "$ROOT"
VERSION=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' packages/remotesend/Cargo.toml)
check_version "$VERSION"
if [[ -n "${REMOTESEND_NOTARY_PROFILE:-}" && -z "${REMOTESEND_SIGN_ID:-}" ]]; then
  fail 'Set REMOTESEND_SIGN_ID to sign the CLI before notarization'
fi

build_cli() {
  local target=$1 label=$2 name binary
  name="RemoteSend-CLI-$VERSION-macos-$label"
  cargo build --locked --release --package remotesend --bin remotesend --target "$target"
  mkdir "$STAGE/$name"
  binary="$STAGE/$name/remotesend"
  install -m 755 "${CARGO_TARGET_DIR:-target}/$target/release/remotesend" "$binary"
  if [[ -n "${REMOTESEND_SIGN_ID:-}" ]]; then
    codesign --force --timestamp --options runtime --sign "$REMOTESEND_SIGN_ID" "$binary"
  else
    codesign --force --sign - "$binary"
  fi
  codesign --verify --strict "$binary"

  # The notarization ticket for a bare executable is fetched online by Gatekeeper.
  if [[ -n "${REMOTESEND_NOTARY_PROFILE:-}" ]]; then
    ditto -c -k --keepParent "$binary" "$STAGE/$name.zip"
    xcrun notarytool submit "$STAGE/$name.zip" --wait --keychain-profile "$REMOTESEND_NOTARY_PROFILE" \
      --output-format plist > "$STAGE/$name.plist"
    [[ "$(plutil -extract status raw "$STAGE/$name.plist")" == Accepted ]] || fail "Notarization failed for $name"
  fi
  COPYFILE_DISABLE=1 tar -czf "$STAGE/$name.tar.gz" -C "$STAGE/$name" remotesend
  publish_artifact "$STAGE/$name.tar.gz"
}

case "${1:-all}" in
  arm64) build_cli aarch64-apple-darwin arm-64 ;;
  x64) build_cli x86_64-apple-darwin x86-64 ;;
  all) build_cli aarch64-apple-darwin arm-64
       build_cli x86_64-apple-darwin x86-64 ;;
  *) fail 'Expected all, arm64 or x64' ;;
esac
