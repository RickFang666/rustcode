#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-v0.1.0-preview.2}"
ARCH="${2:-$(uname -m)}"
HOST_ARCH="$(uname -m)"
if [[ "$ARCH" != "universal" && "$HOST_ARCH" != "$ARCH" ]]; then
  echo "runner architecture $HOST_ARCH does not match requested $ARCH" >&2
  exit 1
fi

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$REPO/target/release/rustcode"
DIST="$REPO/dist"
NAME="RustCode-${VERSION}-macos-${ARCH}"
STAGE="$DIST/$NAME"
APP="$STAGE/RustCode.app"
ARCHIVE="$DIST/$NAME.tar.gz"

if [[ ! -f "$BINARY" ]]; then
  echo "release binary not found: $BINARY" >&2
  exit 1
fi
mkdir -p "$DIST"
if [[ -e "$STAGE" ]]; then
  case "$STAGE" in
    "$DIST"/RustCode-*) rm -rf -- "$STAGE" ;;
    *) echo "refusing to remove unexpected path: $STAGE" >&2; exit 1 ;;
  esac
fi
rm -f -- "$ARCHIVE" "$ARCHIVE.sha256"

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BINARY" "$APP/Contents/MacOS/rustcode"
chmod +x "$APP/Contents/MacOS/rustcode"
BUNDLE_VERSION="${VERSION#v}"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>RustCode</string>
  <key>CFBundleExecutable</key><string>rustcode</string>
  <key>CFBundleIdentifier</key><string>com.rickfang.rustcode</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>RustCode</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${BUNDLE_VERSION}</string>
  <key>CFBundleVersion</key><string>${BUNDLE_VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

for file in README.md README.zh-CN.md LICENSE-MIT LICENSE-APACHE THIRD_PARTY_NOTICES.md; do
  if [[ -f "$REPO/$file" ]]; then cp "$REPO/$file" "$STAGE/$file"; fi
done
cp -R "$REPO/docs" "$STAGE/docs"
mkdir -p "$STAGE/examples"
cp -R "$REPO/examples/demo-workspace" "$STAGE/examples/demo-workspace"

# Ad-hoc signing makes the preview bundle launchable without Apple Developer credentials.
codesign --force --deep --sign - "$APP"
tar -C "$DIST" -czf "$ARCHIVE" "$NAME"
(cd "$DIST" && shasum -a 256 "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
echo "Package: $ARCHIVE"
cat "$ARCHIVE.sha256"
