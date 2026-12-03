#!/usr/bin/env bash
# Yıldırım.app (ve isteğe bağlı .dmg) üretir.
#   script/bundle-macos.sh          → dist/Yıldırım.app
#   script/bundle-macos.sh --dmg    → dist/Yıldırım.app + dist/Yildirim-<sürüm>.dmg
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
APP="dist/Yıldırım.app"

cargo build --release
[ -f assets/icon.png ] || cargo run --quiet --example make_icon -- assets/icon.png

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/yildirim "$APP/Contents/MacOS/yildirim"

ICONSET=$(mktemp -d)/AppIcon.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Yıldırım</string>
  <key>CFBundleDisplayName</key><string>Yıldırım</string>
  <key>CFBundleIdentifier</key><string>dev.yildirim.app</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>yildirim</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict>
</plist>
PLIST

# İmzasız derlemeler için yerel (ad-hoc) imza: kendi Mac'inizde uyarısız açılır.
codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
echo "Hazır: $APP"

if [ "${1:-}" = "--dmg" ]; then
  DMG="dist/Yildirim-${VERSION}.dmg"
  rm -f "$DMG"
  hdiutil create -volname "Yıldırım" -srcfolder "$APP" -ov -format UDZO "$DMG" >/dev/null
  echo "Hazır: $DMG"
fi
