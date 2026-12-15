#!/usr/bin/env bash
# Builds the app icon from the repo logo (docs/logo.svg): icon.png (1024 px, set at runtime) and
# icon.icns (for `rune bundle`). The logo is drawn at 824 px in the middle of a 1024 canvas, the
# macOS app icon grid, so it sits the same size as other Dock icons.
# Quick Look draws the SVG (ImageMagick's own SVG renderer ignores the logo's clip path) on white,
# so the corners are cut back out with the logo's own radius (14 of 64). macOS only: qlmanage,
# sips, iconutil, plus ImageMagick.
set -euo pipefail
cd "$(dirname "$0")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
qlmanage -t -s 824 -o "$work" ../../../docs/logo.svg </dev/null >/dev/null 2>&1
magick -size 824x824 xc:black -fill white -draw "roundrectangle 0,0 823,823 180,180" "$work/mask.png"
magick "$work/logo.svg.png" -alpha off "$work/mask.png" -alpha off -compose CopyOpacity -composite \
  -compose Over -background none -gravity center -extent 1024x1024 PNG32:icon.png
mkdir "$work/icon.iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size icon.png --out "$work/icon.iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double icon.png --out "$work/icon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$work/icon.iconset" -o icon.icns
echo "wrote icon.png and icon.icns"
