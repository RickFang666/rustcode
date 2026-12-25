#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-v0.1.0-preview.2}"
ARCH="${2:-$(uname -m)}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="$REPO/target/release/rustcode"
DIST="$REPO/dist"
NAME="RustCode-${VERSION}-linux-${ARCH}"
STAGE="$DIST/$NAME"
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
mkdir -p "$STAGE/examples"
cp "$BINARY" "$STAGE/rustcode"
chmod +x "$STAGE/rustcode"
for file in README.md README.zh-CN.md LICENSE-MIT LICENSE-APACHE THIRD_PARTY_NOTICES.md; do
  if [[ -f "$REPO/$file" ]]; then cp "$REPO/$file" "$STAGE/$file"; fi
done
cp -R "$REPO/docs" "$STAGE/docs"
cp -R "$REPO/examples/demo-workspace" "$STAGE/examples/demo-workspace"
cat > "$STAGE/rustcode.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=RustCode
Comment=Native Rust code editor with a VS Code-style workflow
Exec=rustcode
Terminal=false
Categories=Development;IDE;
DESKTOP
tar -C "$DIST" -czf "$ARCHIVE" "$NAME"
(cd "$DIST" && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
echo "Package: $ARCHIVE"
cat "$ARCHIVE.sha256"
