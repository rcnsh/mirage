#!/usr/bin/env bash
# Regenerates every stored screenshot in crates/mirage-app/screenshots/ from its scene
# (src/scenes.rs: made-up data, no engine, no network), after building the app, and the copy of
# the run view the website shows.
#
#   crates/mirage-app/screenshots.sh              # rewrites the stored screenshots
#   crates/mirage-app/screenshots.sh --out DIR    # writes them to DIR instead, to compare
#
# SHOTS is the one list of what's stored: file name, scene, window size, theme. A test
# (tests/ui.rs, the_screenshot_script_covers_every_stored_screenshot) fails when a file in
# screenshots/ isn't listed here or a listed scene doesn't exist.
set -euo pipefail

SHOTS="
about              about              1280x800   light
chat-empty         chat-empty         1280x800   light
chat-fork          chat-fork          1280x800   light
chat-fork-dark     chat-fork          1280x800   dark
connections        connections        1280x1040  light
environment-work   environment-work   1280x900   light
environments       environments       1280x900   light
gateway-failed     gateway-failed     1280x800   light
run-detail         run-detail         1280x800   light
run-output         run-output         1280x800   light
run-running        run-running        1280x800   light
runs               runs               1280x800   light
runs-running       runs-running       1280x800   light
settings           settings           1280x800   light
settings-accounts  settings-accounts  1280x800   light
settings-brave     settings-brave     1280x1000  light
settings-gateway   settings-gateway   1280x800   light
settings-models    settings-models    1280x800   light
"

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="$here/screenshots"
if [ "${1:-}" = "--out" ]; then
  out="${2:?--out needs a folder}"
  mkdir -p "$out"
fi

cargo build -p mirage-app --manifest-path "$root/Cargo.toml"
app="${CARGO_TARGET_DIR:-$root/target}/debug/mirage-app"

echo "$SHOTS" | while read -r file scene size theme; do
  [ -z "$file" ] && continue
  "$app" --snap "$out/$file.png" --scene "$scene" --size "$size" --theme "$theme" --scale 1 --settle >/dev/null
  echo "$out/$file.png"
done

# The website shows the run view too (site/src/pages/index.astro), at twice the pixels.
if [ "$out" = "$here/screenshots" ]; then
  "$app" --snap "$root/site/src/assets/run-detail.png" --scene run-detail --size 1280x800 --theme light --scale 2 --settle >/dev/null
  echo "$root/site/src/assets/run-detail.png"
fi
