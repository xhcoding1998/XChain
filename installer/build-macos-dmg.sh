#!/usr/bin/env bash
set -euo pipefail

# X链 (XChain) macOS .app & .dmg One-Click Packager
# Usage:
#   ./installer/build-macos-dmg.sh            # builds for current Mac arch (arm64 or x86_64)
#   ./installer/build-macos-dmg.sh arm64      # Apple Silicon (M1/M2/M3/M4)
#   ./installer/build-macos-dmg.sh x64        # Intel Mac

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${VERSION:-1.0.0}"
ARCH_ARG="${1:-$(uname -m)}"

if [[ "$ARCH_ARG" == "arm64" || "$ARCH_ARG" == "aarch64" ]]; then
  RUST_TARGET="aarch64-apple-darwin"
  DMG_ARCH="arm64"
  MIHOMO_KEY="darwin-arm64"
else
  RUST_TARGET="x86_64-apple-darwin"
  DMG_ARCH="x64"
  MIHOMO_KEY="darwin-amd64"
fi

echo "==> Building XChain ${VERSION} for macOS (${DMG_ARCH} / ${RUST_TARGET})..."
cd "$ROOT_DIR"
rustup target add "$RUST_TARGET" >/dev/null 2>&1 || true
cargo build --release -p ferrum-desktop --target "$RUST_TARGET"

APP_DIR="$ROOT_DIR/target/macos-bundle/XChain.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/target/$RUST_TARGET/release/XChain" "$APP_DIR/Contents/MacOS/XChain"
chmod +x "$APP_DIR/Contents/MacOS/XChain"

# Download & bundle matching Mihomo kernel if not already provided
MIHOMO_BIN="$APP_DIR/Contents/MacOS/mihomo"
if [[ -f "$ROOT_DIR/target/$RUST_TARGET/release/mihomo" ]]; then
  cp "$ROOT_DIR/target/$RUST_TARGET/release/mihomo" "$MIHOMO_BIN"
else
  echo "==> Downloading latest Mihomo (${MIHOMO_KEY}) from MetaCubeX..."
  DL_URL=$(curl -fsSL https://api.github.com/repos/MetaCubeX/mihomo/releases/latest \
    | python3 -c "import sys,json; assets=json.load(sys.stdin)['assets']; print(next(a['browser_download_url'] for a in assets if '${MIHOMO_KEY}' in a['name'] and a['name'].endswith('.gz') and 'go120' not in a['name'] and 'compatible' not in a['name']))")
  curl -fsSL "$DL_URL" | gunzip -c > "$MIHOMO_BIN"
fi
chmod +x "$MIHOMO_BIN"

# Generate AppIcon.icns from assets/XChain.ico (or SVG) using macOS built-in sips + iconutil
ICONSET="$ROOT_DIR/target/macos-bundle/AppIcon.iconset"
rm -rf "$ICONSET"
mkdir -p "$ICONSET"
PNG_TMP="$ROOT_DIR/target/macos-bundle/icon_256.png"
if sips -s format png "$ROOT_DIR/assets/XChain.ico" --out "$PNG_TMP" >/dev/null 2>&1; then
  for sz in 16 32 64 128 256 512; do
    sips -z $sz $sz "$PNG_TMP" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null 2>&1 || true
  done
  cp "$ICONSET/icon_32x32.png" "$ICONSET/icon_16x16@2x.png" 2>/dev/null || true
  cp "$ICONSET/icon_64x64.png" "$ICONSET/icon_32x32@2x.png" 2>/dev/null || true
  cp "$ICONSET/icon_256x256.png" "$ICONSET/icon_128x128@2x.png" 2>/dev/null || true
  cp "$ICONSET/icon_512x512.png" "$ICONSET/icon_256x256@2x.png" 2>/dev/null || true
  iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/AppIcon.icns" || true
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>X链</string>
  <key>CFBundleDisplayName</key>
  <string>X链</string>
  <key>CFBundleIdentifier</key>
  <string>com.xchain.desktop</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleExecutable</key>
  <string>XChain</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
</dict>
</plist>
EOF

# Ad-hoc codesign so macOS Gatekeeper allows local launch cleanly
codesign --force --deep --sign - "$APP_DIR" || true

# Build compressed .dmg with /Applications drag-to-install symlink
STAGE_DIR="$ROOT_DIR/target/macos-bundle/dmg-stage"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"
cp -R "$APP_DIR" "$STAGE_DIR/XChain.app"
ln -s /Applications "$STAGE_DIR/Applications"

mkdir -p "$ROOT_DIR/dist"
DMG_OUT="$ROOT_DIR/dist/XChain-${VERSION}-macos-${DMG_ARCH}.dmg"
rm -f "$DMG_OUT"
hdiutil create -volname "X链 ${VERSION}" -srcfolder "$STAGE_DIR" -ov -format UDZO "$DMG_OUT"

echo "==> Done: $DMG_OUT"
