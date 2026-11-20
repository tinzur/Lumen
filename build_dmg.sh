#!/usr/bin/env bash
# Build Lumen.app and Lumen.dmg from source.
#
#   ./build_dmg.sh                 release build, icon, app bundle, DMG
#   ./build_dmg.sh --no-fetch      never download tooling; use .icns only if
#                                  no asset-catalog compiler is installed
#   ./build_dmg.sh --no-sign       skip the ad-hoc code signature
#   ./build_dmg.sh --no-dmg        build dist/Lumen.app only
#   ./build_dmg.sh --clean         remove dist/ and generated icons first
#
# Output: dist/Lumen.app and dist/Lumen.dmg
#
# Icon
# ----
# The app icon is generated from the same bulb geometry as the menu bar glyph
# (lumen-rs/make_icon.py). Two formats are installed:
#
#   Contents/Resources/Lumen.icns   legacy icon, used by macOS 15 and earlier
#   Contents/Resources/Assets.car    macOS 26+ Liquid Glass icon stack, with
#                                   separate light and dark appearances
#
# The asset catalog needs `actool`. Apple ships it with Xcode; on a machine
# with only the Command Line Tools, this script builds the MIT-licensed
# clean-room implementation (github.com/viraptor/actool) once into
# lumen-rs/.build-tools/. If neither is available and --no-fetch is set, the
# script falls back to the .icns alone and says so.
#
# Lumen is a menu bar agent (LSUIElement), so macOS deliberately shows no Dock
# icon. The same bundle icon is used by Finder, Launchpad, the Applications
# folder and the DMG, and macOS picks its light or dark appearance there.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RS="$ROOT/lumen-rs"
DIST="$ROOT/dist"
APP="$DIST/Lumen.app"
DMG="$DIST/Lumen.dmg"
MANIFEST="$RS/Cargo.toml"
BINARY="$RS/target/release/lumen"

APP_NAME="Lumen"
BUNDLE_ID="local.lumen.menubar"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$MANIFEST" | head -1)"

FETCH=1
SIGN=1
MAKE_DMG=1
CLEAN=0
for arg in "$@"; do
  case "$arg" in
    --no-fetch) FETCH=0 ;;
    --no-sign) SIGN=0 ;;
    --no-dmg) MAKE_DMG=0 ;;
    --clean) CLEAN=1 ;;
    -h|--help) sed -n '2,30p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done

cd "$ROOT"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "FAIL: Lumen is a macOS app; this script must run on macOS." >&2
  exit 1
fi
for tool in cargo python3 hdiutil iconutil sips codesign plutil; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "FAIL: $tool is required but was not found." >&2
    exit 1
  }
done
if [[ -z "$VERSION" ]]; then
  echo "FAIL: could not read version from $MANIFEST" >&2
  exit 1
fi

if [[ "$CLEAN" -eq 1 ]]; then
  echo "== Cleaning =="
  rm -rf "$DIST" "$RS/Lumen.icns" "$RS/Lumen-Dark.icns" "$RS/Lumen.icon"
fi

echo "== Building Lumen $VERSION (release) =="
cargo build --manifest-path "$MANIFEST" --release --quiet
test -x "$BINARY"

echo "== Generating icon artwork =="
python3 "$RS/make_icon.py" \
  --icns "$RS/Lumen.icns" \
  --dark-icns "$RS/Lumen-Dark.icns" \
  --icon-bundle "$RS/Lumen.icon"

mkdir -p "$DIST"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp "$BINARY" "$APP/Contents/MacOS/lumen"
chmod +x "$APP/Contents/MacOS/lumen"
cp "$RS/Lumen.icns" "$APP/Contents/Resources/Lumen.icns"

# ---- asset catalog (optional, needs actool) --------------------------------

find_actool() {
  if [[ -n "${ACTOOL:-}" && -x "${ACTOOL}" ]]; then
    printf '%s\n' "$ACTOOL"
    return 0
  fi
  local x
  if x="$(xcrun --find actool 2>/dev/null)" && [[ -x "$x" ]]; then
    printf '%s\n' "$x"
    return 0
  fi
  for x in "$RS/tools/actool" "$RS/.build-tools/actool"; do
    if [[ -x "$x" ]]; then
      printf '%s\n' "$x"
      return 0
    fi
  done
  return 1
}

build_actool() {
  local out="$RS/.build-tools/actool"
  local tmp
  tmp="$(mktemp -d)"
  echo "== Building actool (clean-room, no Xcode needed) =="
  if ! git clone --depth 1 https://github.com/viraptor/actool.git "$tmp/actool" >/dev/null 2>&1; then
    rm -rf "$tmp"
    return 1
  fi
  if ! cargo build --release --quiet --manifest-path "$tmp/actool/Cargo.toml"; then
    rm -rf "$tmp"
    return 1
  fi
  mkdir -p "$(dirname "$out")"
  cp "$tmp/actool/target/release/actool" "$out"
  chmod +x "$out"
  rm -rf "$tmp"
}

install_assets_car() {
  local actool_bin="$1"
  local res="$APP/Contents/Resources"
  local out partial log
  # Compile into a scratch directory. actool also emits its own <name>.icns,
  # which rasterises only the icon layers (a bare bulb with no tile) and would
  # overwrite the hand-built Lumen.icns that older macOS versions use.
  out="$(mktemp -d -t lumen-assets)"
  partial="$(mktemp -t lumen-actool)"
  log="$(mktemp -t lumen-actool-log)"
  rm -f "$partial"

  echo "== Compiling Liquid Glass icon (light + dark) =="
  # Keep actool's own diagnostics. Discarding them is how a silently failing
  # Apple actool on CI stayed invisible: the build just fell back to .icns and
  # said nothing about why.
  if ! "$actool_bin" "$RS/Lumen.icon" \
      --compile "$out" \
      --app-icon "$APP_NAME" \
      --platform macosx \
      --minimum-deployment-target 26.0 \
      --target-device mac \
      --development-region en \
      --include-all-app-icons \
      --enable-on-demand-resources NO \
      --output-partial-info-plist "$partial" \
      --output-format human-readable-text >"$log" 2>&1; then
    echo "   actool failed ($actool_bin):" >&2
    sed 's/^/     /' "$log" >&2
    rm -rf "$out" "$partial" "$log"
    return 1
  fi
  rm -f "$partial"

  # A successful exit is not proof the stack was written: an old actool
  # silently emits nothing for an .icon it does not understand. Check that
  # the catalog really carries rasterised icon renditions. Capture the dump
  # first: `assetutil | grep -q` makes assetutil die on SIGPIPE and, with
  # pipefail, turns a perfectly good catalog into a failure.
  local info ok=1
  info="$(mktemp -t lumen-carinfo)"
  if [[ ! -s "$out/Assets.car" ]]; then
    ok=0
  elif ! assetutil --info "$out/Assets.car" > "$info" 2>/dev/null; then
    ok=0
  elif ! grep -q 'Icon Image' "$info"; then
    ok=0
  fi
  rm -f "$info"
  if [[ "$ok" -eq 0 ]]; then
    echo "   actool produced no usable icon stack; keeping .icns only." >&2
    rm -rf "$out"
    return 1
  fi

  cp "$out/Assets.car" "$res/Assets.car"
  rm -rf "$out"
  return 0
}

HAVE_CAR=0

# Apple's actool is preferred, but Xcode 26.6's build crashes on this .icon
# ("attempt to insert nil object from objects[0]" while selecting Icon Composer
# items), so a failure there is not the end of the road: the clean-room actool
# compiles the same bundle correctly. Try each available compiler in turn and
# keep the first that produces a usable stack.
try_actool() {
  local bin="$1"
  [[ -x "$bin" ]] || return 1
  if install_assets_car "$bin"; then
    echo "   icon stack compiled with $bin"
    HAVE_CAR=1
    return 0
  fi
  return 1
}

if ACTOOL_BIN="$(find_actool)"; then
  try_actool "$ACTOOL_BIN" || true
fi

if [[ "$HAVE_CAR" -eq 0 && "$FETCH" -eq 1 ]]; then
  # Either no compiler was found, or the one that was found failed. Build the
  # clean-room actool unless it is already cached from an earlier run.
  if [[ -x "$RS/.build-tools/actool" ]] || build_actool; then
    try_actool "$RS/.build-tools/actool" || true
  else
    echo "   could not build actool." >&2
  fi
fi

if [[ "$HAVE_CAR" -eq 0 ]]; then
  if [[ "$FETCH" -eq 0 ]]; then
    echo "   no working actool and --no-fetch was given; using the .icns icon only." >&2
  else
    echo "   no working actool; using the .icns icon only." >&2
  fi
fi

# ---- Info.plist ------------------------------------------------------------

ICON_NAME_ENTRY=""
if [[ "$HAVE_CAR" -eq 1 ]]; then
  ICON_NAME_ENTRY="  <key>CFBundleIconName</key><string>$APP_NAME</string>"
fi

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_NAME</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>lumen</string>
  <key>CFBundleIconFile</key><string>Lumen.icns</string>
$ICON_NAME_ENTRY
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Lumen listens to audio so your light can pulse to your music.</string>
  <key>NSHumanReadableCopyright</key><string>Lumen — local Tuya light control</string>
</dict>
</plist>
PLIST

echo "== Verifying bundle =="
plutil -lint "$APP/Contents/Info.plist" >/dev/null
if ! plutil -extract NSMicrophoneUsageDescription raw \
    "$APP/Contents/Info.plist" >/dev/null 2>&1; then
  echo "FAIL: NSMicrophoneUsageDescription missing; macOS would kill the app" \
       "on first microphone access (Music tab)." >&2
  exit 1
fi
if [[ "$HAVE_CAR" -eq 1 ]] && \
   [[ "$(plutil -extract CFBundleIconName raw "$APP/Contents/Info.plist")" != "$APP_NAME" ]]; then
  echo "FAIL: CFBundleIconName does not match the compiled icon ($APP_NAME)." >&2
  exit 1
fi

if [[ "$SIGN" -eq 1 ]]; then
  echo "== Signing (ad-hoc) =="
  codesign --force --deep --sign - "$APP" >/dev/null 2>&1
  codesign --verify --strict "$APP" >/dev/null
fi

# ---- DMG -------------------------------------------------------------------

if [[ "$MAKE_DMG" -eq 1 ]]; then
  echo "== Building DMG =="
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  cp -R "$APP" "$STAGE/"
  ln -s /Applications "$STAGE/Applications"

  rm -f "$DMG"
  if diskutil image create from --format UDZO --volumeName "$APP_NAME" \
      "$STAGE" "$DMG" >/dev/null 2>&1; then
    :
  else
    # Older macOS (the diskutil subcommand is recent). hdiutil still works.
    hdiutil create \
      -volname "$APP_NAME" \
      -srcfolder "$STAGE" \
      -ov -format UDZO -fs HFS+ \
      "$DMG" >/dev/null
  fi

  # Give the .dmg file itself the Lumen icon in Finder, so the download looks
  # like the app instead of a generic disk image. Resource-fork editing is
  # optional: never fail the build over it.
  if command -v Rez >/dev/null 2>&1 && command -v DeRez >/dev/null 2>&1 \
     && command -v SetFile >/dev/null 2>&1; then
    ICON_TMP="$(mktemp -d)"
    if sips -i "$RS/Lumen.icns" >/dev/null 2>&1 \
       && DeRez -only icns "$RS/Lumen.icns" > "$ICON_TMP/icon.rsrc" 2>/dev/null \
       && Rez -append "$ICON_TMP/icon.rsrc" -o "$DMG" >/dev/null 2>&1 \
       && SetFile -a C "$DMG" >/dev/null 2>&1; then
      :
    fi
    rm -rf "$ICON_TMP"
  fi
fi

echo
echo "Built:"
echo "  $APP"
if [[ "$HAVE_CAR" -eq 1 ]]; then
  echo "    icon: Assets.car (light + dark) + Lumen.icns"
else
  echo "    icon: Lumen.icns (no Assets.car on this machine)"
fi
if [[ "$MAKE_DMG" -eq 1 ]]; then
  echo "  $DMG  ($(du -h "$DMG" | cut -f1))"
fi
echo
echo "Install: open the DMG and drag Lumen to Applications."
echo "First launch: right-click → Open (ad-hoc signed, not notarised)."
