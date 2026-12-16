#!/usr/bin/env bash
# Draws the share image, public/og.png (1200x630), from og.html with a headless Chromium.
# Run it after changing og.html; it loads the fonts from Google Fonts, so it needs the network.
#
#   site/og/render.sh                       # uses $CHROME, else a Chromium it finds
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
chrome="${CHROME:-}"
if [ -z "$chrome" ]; then
  for c in "/Applications/Helium.app/Contents/MacOS/Helium" "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" "/Applications/Chromium.app/Contents/MacOS/Chromium" "$(command -v chromium || true)" "$(command -v google-chrome || true)"; do
    if [ -n "$c" ] && [ -x "$c" ]; then
      chrome="$c"
      break
    fi
  done
fi
[ -n "$chrome" ] || { echo "no Chromium found: set CHROME to one" >&2; exit 1; }

profile="$(mktemp -d)"
trap 'rm -rf "$profile"' EXIT
"$chrome" --headless=new --disable-gpu --hide-scrollbars --user-data-dir="$profile" --force-device-scale-factor=1 --window-size=1200,630 --virtual-time-budget=8000 --screenshot="$here/../public/og.png" "file://$here/og.html" >/dev/null 2>&1
echo "$here/../public/og.png"
