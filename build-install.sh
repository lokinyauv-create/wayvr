#!/usr/bin/env bash
# ONE build for both runtimes (Monado and SteamVR): builds WayVR with both backends,
# repacks it and installs ~/Applications/WayVR-monado.AppImage (used by vr-start and the VR Auto Launcher).
# Always use this script: never keep a separate SteamVR build.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"
CMAKE_POLICY_VERSION_MINIMUM=3.5 cargo build --release -p wayvr --bin wayvr
APP="$HOME/Applications/WayVR-monado.AppImage"
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
cd "$W"
"$APP" --appimage-extract >/dev/null 2>&1
cp "$OLDPWD/target/release/wayvr" squashfs-root/usr/bin/wayvr
patchelf --set-rpath '$ORIGIN/../lib' squashfs-root/usr/bin/wayvr
APPIMAGE_EXTRACT_AND_RUN=1 "$HOME/вайп-кодерка/архів-monado-wayvr/appimage/appimagetool-x86_64.AppImage" squashfs-root new.AppImage >/dev/null 2>&1
cp "$APP" "$APP.bak-last"
mv -f new.AppImage "$APP"; chmod +x "$APP"
echo "installed $APP"
