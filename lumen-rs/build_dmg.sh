#!/bin/bash
# Build Lumen.app from the Rust binary, then package it as a DMG.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$HERE"

APP_NAME="Lumen"
BUNDLE="$HERE/$APP_NAME.app"
DMG="$HERE/$APP_NAME.dmg"
VERSION="1.0.0"

echo "== Building release binary =="
cargo build --release

echo "== Generating app icon =="
# The bundle had no .icns at all, so Finder and the Dock showed the generic
# application icon while the menu bar had a proper bulb. The icon is generated
# from the same geometry as the menu bar glyph rather than checked in, so the
# two cannot drift apart.
python3 "$HERE/make_icon.py" "$HERE/Lumen.icns"

echo "== Assembling $APP_NAME.app =="
rm -rf "$BUNDLE"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"

cp target/release/lumen "$BUNDLE/Contents/MacOS/lumen"
chmod +x "$BUNDLE/Contents/MacOS/lumen"
cp "$HERE/Lumen.icns" "$BUNDLE/Contents/Resources/Lumen.icns"

cat > "$BUNDLE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_NAME</string>
  <key>CFBundleIdentifier</key><string>local.lumen.menubar</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>lumen</string>
  <key>CFBundleIconFile</key><string>Lumen</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Lumen listens to audio so your light can pulse to your music.</string>
  <key>NSHumanReadableCopyright</key><string>Lumen — local Tuya light control</string>
</dict>
</plist>
PLIST

# Ad-hoc sign so macOS accepts it locally without a developer certificate.
echo "== Signing (ad-hoc) =="
codesign --force --deep --sign - "$BUNDLE" 2>&1 | tail -2 || echo "  (codesign skipped)"

echo "== Verifying bundle =="
plutil -lint "$BUNDLE/Contents/Info.plist"

# A privacy-sensitive API without its usage description is not a permission
# failure: macOS terminates the process. AudioQueue input is opened from the
# Music tab, so the key must be in the assembled bundle, not just above.
if ! plutil -extract NSMicrophoneUsageDescription raw \
	"$BUNDLE/Contents/Info.plist" >/dev/null 2>&1; then
	echo
	echo "FAIL: NSMicrophoneUsageDescription is missing from:" >&2
	echo "  $BUNDLE/Contents/Info.plist" >&2
	echo "  macOS kills the app on the first microphone access without it," >&2
	echo "  which makes the Music tab unusable in the packaged build." >&2
	exit 1
fi

codesign --verify --verbose "$BUNDLE" 2>&1 | tail -2 || true

echo "== Building DMG =="
STAGE="$(mktemp -d)"
cp -R "$BUNDLE" "$STAGE/"
ln -s /Applications "$STAGE/Applications"

rm -f "$DMG"
hdiutil create \
  -volname "$APP_NAME" \
  -srcfolder "$STAGE" \
  -ov -format UDZO \
  "$DMG" >/dev/null

rm -rf "$STAGE"

echo
echo "Built:"
echo "  $BUNDLE"
echo "  $DMG  ($(du -h "$DMG" | cut -f1))"
echo
echo "Install: open the DMG and drag Lumen to Applications."
