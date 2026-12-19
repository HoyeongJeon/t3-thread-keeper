#!/bin/sh
# Installs or updates t3-thread-keeper on Linux (WSL included) or macOS.
# Usage: sh install.sh [tag]     (default: latest release)
set -eu

REPO=HoyeongJeon/t3-thread-keeper
DEST_DIR="$HOME/tools/t3-thread-keeper"
DEST="$DEST_DIR/t3-thread-keeper"
TAG="${1:-}"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) ASSET=t3-thread-keeper-x86_64-unknown-linux-musl ;;
  Darwin-arm64) ASSET=t3-thread-keeper-aarch64-apple-darwin ;;
  Darwin-x86_64) ASSET=t3-thread-keeper-x86_64-apple-darwin ;;
  *) echo "t3-thread-keeper: no build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

command -v curl >/dev/null 2>&1 || { echo "t3-thread-keeper: install curl first" >&2; exit 1; }

# T3RC_DOWNLOAD_BASE is for testing the script against a local server.
BASE="${T3RC_DOWNLOAD_BASE:-https://github.com/$REPO/releases}"
if [ -n "$TAG" ]; then
  URL="$BASE/download/$TAG/$ASSET"
else
  URL="$BASE/latest/download/$ASSET"
fi

mkdir -p "$DEST_DIR"
# Download next to the target and rename over it: a rename never disturbs
# threads already running the old file.
TMP="$DEST_DIR/.t3-thread-keeper.new.$$"
trap 'rm -f "$TMP"' EXIT
curl -fsSL -o "$TMP" "$URL" || { echo "t3-thread-keeper: download failed: $URL" >&2; exit 1; }
chmod +x "$TMP"
if [ "$(uname -s)" = Darwin ]; then
  xattr -d com.apple.quarantine "$TMP" 2>/dev/null || true
fi

if [ -f "$DEST" ]; then
  cp -p "$DEST" "$DEST.old"
fi
mv -f "$TMP" "$DEST"
trap - EXIT

echo "t3-thread-keeper ${TAG:-(latest release)} installed at $DEST"

SETTINGS="$HOME/.t3/userdata/settings.json"
if [ ! -f "$SETTINGS" ] || ! grep -q "$DEST" "$SETTINGS"; then
  echo "Next: in T3 on this machine, set Settings > Providers > Claude > Binary path to:"
  echo "  $DEST"
fi
