#!/usr/bin/env bash
# Build the macOS Vision OCR helper into runtime/bin/vision/. Needs the Xcode command line tools.
# The engine finds it there, or next to the program.
set -euo pipefail
[[ "$(uname -s)" == "Darwin" ]] || { echo "macOS only" >&2; exit 1; }
ROOT="$(cd "$(dirname "$0")" && pwd)"
DEST="$ROOT/bin/vision"
mkdir -p "$DEST"
swiftc -O -target arm64-apple-macos13 -o "$DEST/pramanam-vision" "$ROOT/vision/main.swift"
echo "built $DEST/pramanam-vision"
