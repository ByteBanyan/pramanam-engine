#!/usr/bin/env bash
# Fetch the pinned llama.cpp build for this machine into runtime/bin/llama/<platform>/.
# Source: https://github.com/ggml-org/llama.cpp/releases (official release builds).
# Only llama-server and the libraries it loads are kept (symlinks resolved).
# On Windows and Linux it runs on the processor. `--vulkan` fetches the build that uses the graphics card.
# Models are not fetched here: `pramanam engines --fetch` downloads them (engine/src/models.rs).
set -euo pipefail

BUILD="b13468"

VULKAN=""
case "${1:-}" in
  "") ;;
  --vulkan) VULKAN=1 ;;
  *) echo "usage: $0 [--vulkan]" >&2; exit 1 ;;
esac

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    PLATFORM="mac-arm64"
    ASSET="llama-$BUILD-bin-macos-arm64.tar.gz"
    SHA256="933d0ac3a2725b55c5a672f616f2169a35ef071d559323f1de818e7eaeb99b3e"
    ;;
  # Windows, from Git Bash.
  MINGW64_NT-*-x86_64 | MSYS_NT-*-x86_64)
    PLATFORM="win-x64"
    ASSET="llama-$BUILD-bin-win-cpu-x64.zip"
    SHA256="5706b68670a49b95b18ef7a4d2a35accc9c6d1ab8c3bf1829facec4979f3692c"
    if [[ -n "$VULKAN" ]]; then
      ASSET="llama-$BUILD-bin-win-vulkan-x64.zip"
      SHA256="c735ad82548d49a98ea5f43cc486fba2e73c4e9077bf6bb7db9234c6c4cd50d3"
    fi
    ;;
  Linux-x86_64)
    PLATFORM="linux-x64"
    ASSET="llama-$BUILD-bin-ubuntu-x64.tar.gz"
    SHA256="2f6ea9c46364f656f37def5a3ca20ff08b6cc9bda67b5551cdf0d6ac48f4a126"
    if [[ -n "$VULKAN" ]]; then
      ASSET="llama-$BUILD-bin-ubuntu-vulkan-x64.tar.gz"
      SHA256="a8fc6238ae7864d6b7ad700f2da635add4c841b894db6b954c8ef7cc860344c9"
    fi
    ;;
  *)
    echo "No pinned llama.cpp build for $(uname -s)-$(uname -m) yet; add one here." >&2
    exit 1
    ;;
esac

sha256() { if command -v sha256sum >/dev/null; then sha256sum -c - ; else shasum -a 256 -c - ; fi; }
ROOT="$(cd "$(dirname "$0")" && pwd)"
DEST="$ROOT/bin/llama/$PLATFORM"
# The file it came from is noted too, so asking for the other build replaces it.
if [[ "$(cat "$DEST/VERSION.pinned" 2>/dev/null)" == "$BUILD" && "$(cat "$DEST/ASSET" 2>/dev/null)" == "$ASSET" ]]; then
  echo "llama.cpp $BUILD already in $DEST"
  exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
curl -sSfL -o "$TMP/download" "https://github.com/ggml-org/llama.cpp/releases/download/$BUILD/$ASSET"
echo "$SHA256  $TMP/download" | sha256 >/dev/null
mkdir "$TMP/files"
case "$ASSET" in
  # Git Bash has no unzip; Windows' own tar opens zip files.
  *.zip) "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -xf "$(cygpath -w "$TMP/download")" -C "$(cygpath -w "$TMP/files")" ;;
  *) tar -xzf "$TMP/download" -C "$TMP/files" ;;
esac
SERVER="$(find "$TMP/files" -type f \( -name llama-server -o -name llama-server.exe \) | head -1)"
SRC="$(dirname "$SERVER")"
rm -rf "$DEST"
mkdir -p "$DEST"
cp "$SERVER" "$DEST/"
find "$TMP/files" -name 'LICENSE*' -exec cp {} "$DEST/" \;
if [[ "$PLATFORM" == "mac-arm64" ]]; then
  cp -L "$SRC/libllama-server-impl.dylib" "$DEST/"
  for lib in libllama-common libmtmd libllama libggml libggml-cpu libggml-blas libggml-metal \
             libggml-rpc libggml-base; do
    cp -L "$SRC/$lib.1.dylib" "$DEST/"
  done
else
  # Every library beside it: the processor's own variant is picked when it runs.
  find "$SRC" -maxdepth 1 \( -name '*.dll' -o -name '*.so' -o -name '*.so.*' \) -exec cp -P {} "$DEST/" \;
fi
echo "$ASSET" > "$DEST/ASSET"
echo "$BUILD" > "$DEST/VERSION.pinned"
"$DEST/$(basename "$SERVER")" --version 2>&1 | grep -q "build ${BUILD#b}" || { echo "llama-server did not run" >&2; exit 1; }
echo "llama.cpp $BUILD installed in $DEST"
