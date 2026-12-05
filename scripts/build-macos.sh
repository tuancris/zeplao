#!/usr/bin/env bash
# Build ZepLao for macOS (Apple Silicon + Intel) and package a universal .dmg:
#   dist/ZepLao-<version>-macos-universal.dmg
#
# Requirements: Xcode Command Line Tools, Rust with both Apple targets, CMake, dmgbuild.
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#   brew install cmake
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VER="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
test -n "$VER"
DMGBUILD_BIN="${DMGBUILD_BIN:-dmgbuild}"
if ! command -v "$DMGBUILD_BIN" >/dev/null 2>&1; then
  echo 'dmgbuild is required. Set DMGBUILD_BIN to its executable path.' >&2
  exit 1
fi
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

APP="$WORK/ZepLao.app"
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
swift packaging/macos/dmg-background.swift "$WORK/background.png"

mkdir -p dist
DMG="dist/ZepLao-$VER-macos-universal.dmg"
"$DMGBUILD_BIN" -s packaging/macos/dmg-layout.py \
  -D "app=$APP" -D "background=$WORK/background.png" -D "icon=$WORK/AppIcon.icns" \
  'ZepLao' "$WORK/ZepLao.dmg"
hdiutil verify -quiet "$WORK/ZepLao.dmg"
mv -f "$WORK/ZepLao.dmg" "$DMG"
ls -lh "$DMG"
echo "XONG: $DMG"
