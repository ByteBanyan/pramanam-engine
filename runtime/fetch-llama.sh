#!/usr/bin/env bash
# Fetch the pinned llama.cpp build for this machine into runtime/bin/llama/<platform>/.
# Source: https://github.com/ggml-org/llama.cpp/releases (official release builds).
# Only llama-server and the libraries it loads are kept (symlinks resolved).
# Models are not fetched here: `pramanam engines --fetch` downloads them (engine/src/models.rs).
set -euo pipefail

BUILD="b13468"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    PLATFORM="mac-arm64"
    ASSET="llama-$BUILD-bin-macos-arm64.tar.gz"
    SHA256="933d0ac3a2725b55c5a672f616f2169a35ef071d559323f1de818e7eaeb99b3e"
    ;;
  *)
    echo "No pinned llama.cpp build for $(uname -s)-$(uname -m) yet; add one here." >&2
    exit 1
    ;;
esac

ROOT="$(cd "$(dirname "$0")" && pwd)"
DEST="$ROOT/bin/llama/$PLATFORM"
if [[ -f "$DEST/VERSION.pinned" && "$(cat "$DEST/VERSION.pinned")" == "$BUILD" ]]; then
  echo "llama.cpp $BUILD already in $DEST"
  exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
curl -sSfL -o "$TMP/llama.tgz" "https://github.com/ggml-org/llama.cpp/releases/download/$BUILD/$ASSET"
echo "$SHA256  $TMP/llama.tgz" | shasum -a 256 -c - >/dev/null
tar -xzf "$TMP/llama.tgz" -C "$TMP"
SRC="$TMP/llama-$BUILD"
rm -rf "$DEST"
mkdir -p "$DEST"
cp -L "$SRC/llama-server" "$SRC/LICENSE" "$SRC/libllama-server-impl.dylib" "$DEST/"
for lib in libllama-common libmtmd libllama libggml libggml-cpu libggml-blas libggml-metal \
           libggml-rpc libggml-base; do
  cp -L "$SRC/$lib.1.dylib" "$DEST/"
done
echo "$BUILD" > "$DEST/VERSION.pinned"
"$DEST/llama-server" --version 2>&1 | grep -q "build ${BUILD#b}" || { echo "llama-server did not run" >&2; exit 1; }
echo "llama.cpp $BUILD installed in $DEST"
