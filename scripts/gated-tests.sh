#!/usr/bin/env bash
# Runs the tests `cargo test` ignores because they need local data or a tool CI lacks:
#
#   golden      the Python version's goldens, replayed byte for byte (MIRAGE_GOLDENS, MIRAGE_SNAPSHOTS)
#   real logs   every real run log reads, round-trips and matches what Inspect recorded (MIRAGE_LOGS)
#   inspect     Inspect itself reads Rust-written logs, through uv (MIRAGE_INSPECT=1)
#   live        with --live only: the real app headless, which spends a few haiku calls (MIRAGE_LIVE=1)
#   codex       with --codex only: a real two-turn Codex chat on this machine's Codex sign-in
#               (MIRAGE_LIVE_CODEX=1)
#
# The folders default to goldens/, snapshots/ and logs/ in the checkout; set the variables to use
# others. A missing folder or tool fails the run rather than skipping it. Extra arguments go to
# every cargo test, e.g. `scripts/gated-tests.sh -j 4`.
#
#   scripts/gated-tests.sh [--live] [--codex] [cargo args...]

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

live=0
codex=0
cargo_args=()
for arg in "$@"; do
  case "$arg" in
    --live) live=1 ;;
    --codex) codex=1 ;;
    *) cargo_args+=("$arg") ;;
  esac
done

export MIRAGE_GOLDENS="${MIRAGE_GOLDENS:-$root/goldens}"
export MIRAGE_SNAPSHOTS="${MIRAGE_SNAPSHOTS:-$root/snapshots}"
export MIRAGE_LOGS="${MIRAGE_LOGS:-$root/logs}"
export MIRAGE_INSPECT=1

missing=0
for dir in "$MIRAGE_GOLDENS" "$MIRAGE_SNAPSHOTS" "$MIRAGE_LOGS"; do
  if [ ! -d "$dir" ]; then echo "missing folder: $dir" >&2; missing=1; fi
done
if ! command -v uv >/dev/null 2>&1; then echo "missing tool: uv (the Inspect checks run Inspect through it)" >&2; missing=1; fi
if [ "$missing" = 1 ]; then exit 1; fi

run() {
  echo "==> $*" >&2
  # "${arr[@]+...}" keeps an empty array working under bash 3.2's `set -u`.
  cargo test --locked ${cargo_args[@]+"${cargo_args[@]}"} "$@"
}

run -p mirage-core --test golden -- --ignored
run -p mirage-inspect --test real_logs -- --ignored
run -p mirage-eval --test real_logs -- --ignored
run -p mirage-inspect --test inspect -- --ignored
run -p mirage-eval --test eval -- --ignored --exact inspect_reads_the_log
run -p mirage-eval --test measure -- --ignored --exact inspect_headlines_the_difference
run -p mirage-eval --test openai -- --ignored --exact inspect_reads_a_gpt_models_log_and_can_send_it_on
if [ "$live" = 1 ]; then
  MIRAGE_LIVE=1 run -p mirage-app --test live -- --ignored
fi
if [ "$codex" = 1 ]; then
  MIRAGE_LIVE_CODEX=1 run -p mirage-chat --test codex_live -- --ignored
fi
echo "all gated tests passed" >&2
