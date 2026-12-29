#!/usr/bin/env bash
# Requires Flutter's Linux toolchain, libayatana-appindicator3-dev, appimage-builder,
# squashfs-tools, libfuse2 and zsync. Build on the target architecture.
set -euo pipefail
source "$(dirname "$0")/package_helpers.sh"

case "$(uname -m)" in
  x86_64) recipe=x86_64; flutter_arch=x64; label=x86-64 ;;
  aarch64|arm64) recipe=arm_64; flutter_arch=arm64; label=arm-64 ;;
  *) fail 'Expected Linux x86_64 or aarch64' ;;
esac
for tool in appimage-builder mksquashfs zsyncmake; do
  command -v "$tool" >/dev/null || fail "Missing tool: $tool"
done

(cd "$ROOT/app" && run_flutter build linux --release)
cd "$STAGE"
mkdir -p support/build
cp -R "$ROOT/support/build/appimage" support/build/
cp "support/build/appimage/AppImageBuilder_$recipe.yml" AppImageBuilder.yml
APP_VERSION=$(sed -n 's/^    version: //p' AppImageBuilder.yml)
check_version "$APP_VERSION"
export APP_VERSION
cp -R "$ROOT/app/build/linux/$flutter_arch/release/bundle" AppDir
[[ -x AppDir/remotesend_app ]] || fail 'Missing remotesend_app in the Linux build'
for size in 32 128 256 512; do
  install -Dm644 "$ROOT/app/assets/img/logo-$size.png" "AppDir/usr/share/icons/hicolor/${size}x${size}/apps/remotesend.png"
done
appimage-builder --recipe AppImageBuilder.yml
NAME="RemoteSend-$APP_VERSION-linux-$label.AppImage"
[[ -s "$NAME" && -s "$NAME.zsync" ]] || fail 'AppImage or zsync file missing'
chmod +x "$NAME"
publish_artifact "$NAME"
publish_artifact "$NAME.zsync"
