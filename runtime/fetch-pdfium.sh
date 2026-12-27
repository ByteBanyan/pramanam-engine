#!/usr/bin/env bash
# Fetch the pinned PDFium build for this machine into runtime/bin/pdfium/<platform>/.
# Source: https://github.com/bblanchon/pdfium-binaries (the builds pdfium-render documents).
# The version must match pdfium-render's API feature (engine/Cargo.toml: pdfium_8179).
set -euo pipefail

VERSION="chromium/8179"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    PLATFORM="mac-arm64"
    SHA256="44b7c6f55dd33454d0909728bd0adf6c86a8e141b36f07a6b6f50e228e1dfb46"
    ;;
  *)
    echo "No pinned PDFium build for $(uname -s)-$(uname -m) yet; add one here." >&2
    exit 1
    ;;
esac

ROOT="$(cd "$(dirname "$0")" && pwd)"
DEST="$ROOT/bin/pdfium/$PLATFORM"
if [[ -f "$DEST/VERSION.pinned" && "$(cat "$DEST/VERSION.pinned")" == "$VERSION" ]]; then
  echo "PDFium $VERSION already in $DEST"
  exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
URL="https://github.com/bblanchon/pdfium-binaries/releases/download/$VERSION/pdfium-$PLATFORM.tgz"
curl -sSfL -o "$TMP/pdfium.tgz" "$URL"
echo "$SHA256  $TMP/pdfium.tgz" | shasum -a 256 -c - >/dev/null
rm -rf "$DEST"
mkdir -p "$DEST"
tar -xzf "$TMP/pdfium.tgz" -C "$DEST"
echo "$VERSION" > "$DEST/VERSION.pinned"
echo "PDFium $VERSION installed in $DEST"
