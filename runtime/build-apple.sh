#!/usr/bin/env bash
# Build the Apple on-device language model helper (Foundation Models, macOS 26+) into
# runtime/bin/apple/. Needs Xcode 26 command line tools.
set -euo pipefail
[[ "$(uname -s)" == "Darwin" ]] || { echo "macOS only" >&2; exit 1; }
ROOT="$(cd "$(dirname "$0")" && pwd)"
DEST="$ROOT/bin/apple"
mkdir -p "$DEST"
swiftc -O -target arm64-apple-macos26 -o "$DEST/pramanam-apple" "$ROOT/apple/main.swift"
echo "built $DEST/pramanam-apple"
