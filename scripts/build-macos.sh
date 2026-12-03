#!/usr/bin/env bash
# Build ZepLao for macOS (Apple Silicon + Intel) and package a universal .dmg:
#   dist/ZepLao-<version>-macos-universal.dmg
#
# Requirements: Xcode Command Line Tools, Rust with both Apple targets, CMake.
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#   brew install cmake
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VER="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
test -n "$VER"
echo "== ZepLao $VER (macOS) =="

export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
export CMAKE_POLICY_VERSION_MINIMUM=3.5
# Link libopus statically so the app does not depend on Homebrew dylibs.
export LIBOPUS_STATIC=1 LIBOPUS_NO_PKG=1 OPUS_STATIC=1 OPUS_NO_PKG=1

echo "-- [1/4] Apple Silicon (aarch64)"
CMAKE_TOOLCHAIN_FILE="$ROOT/packaging/macos/toolchain-arm64.cmake" \
  cargo build --release --locked --target aarch64-apple-darwin --bin ZepLao
echo "-- [2/4] Intel (x86_64)"
CMAKE_TOOLCHAIN_FILE="$ROOT/packaging/macos/toolchain-x86_64.cmake" \
  cargo build --release --locked --target x86_64-apple-darwin --bin ZepLao

echo "-- [3/4] Universal binary"
UNIVERSAL="target/universal-apple-darwin/release/ZepLao"
mkdir -p "$(dirname "$UNIVERSAL")"
lipo -create \
  target/aarch64-apple-darwin/release/ZepLao \
  target/x86_64-apple-darwin/release/ZepLao \
  -output "$UNIVERSAL"
lipo -info "$UNIVERSAL"
if otool -L "$UNIVERSAL" | grep -E '/opt/homebrew|/usr/local'; then
  echo "LỖI: binary còn phụ thuộc thư viện Homebrew" >&2
  exit 1
fi

echo "-- [4/4] ZepLao.app + .dmg"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"
for sz in 16 32 128 256 512; do
  sips -s format png -z "$sz" "$sz" src/assets/app_icon.png --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -s format png -z "$sz2" "$sz2" src/assets/app_icon.png --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$WORK/AppIcon.icns"

STAGE="$WORK/stage"
APP="$STAGE/ZepLao.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$UNIVERSAL" "$APP/Contents/MacOS/ZepLao"
chmod +x "$APP/Contents/MacOS/ZepLao"
# Native helpers (notifications, previews). They never bundle Zalo code or assets.
env -u HISTORY_CODEC_ASSETS SWIFT_TARGETS="arm64-apple-macosx11.0,x86_64-apple-macosx11.0" \
  bash native/macos/build-native-helpers.sh "$APP"
python3 packaging/macos/validate-native-bundle.py "$APP" --arches "arm64,x86_64"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$VER" "$APP/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$VER" "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
cp "$WORK/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
cp packaging/windows/disclaimer.en.txt "$APP/Contents/Resources/DISCLAIMER.txt"
cp packaging/windows/disclaimer.vi.txt "$APP/Contents/Resources/DISCLAIMER.vi.txt"
xattr -cr "$APP" || true
# Ad-hoc signature (no Apple Developer ID): users confirm the first launch in Privacy & Security.
codesign --force --sign - "$APP/Contents/Helpers/DailyNotifier.app"
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP"
ln -s /Applications "$STAGE/Applications"

mkdir -p dist
DMG="dist/ZepLao-$VER-macos-universal.dmg"
rm -f "$DMG"
for attempt in 1 2 3 4 5; do
  if hdiutil create -volname "ZepLao" -srcfolder "$STAGE" -ov -fs HFS+ -format UDZO "$DMG"; then
    break
  fi
  echo "hdiutil lần $attempt lỗi, thử lại sau 3 giây..."
  sleep 3
done
test -f "$DMG"
ls -lh "$DMG"
echo "XONG: $DMG"
