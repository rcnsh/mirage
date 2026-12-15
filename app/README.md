# mirage app

A macOS desktop app for mirage, written in Rust with [Rune](https://github.com/anomalyco/rune). It holds no logic of its own and talks only to `mirage serve`'s control API (`/mirage/api/`). It has five screens:

- **Chat**: start a chat on a scenario, then send messages. Send on both webs to fork the next message onto the tampered and the control web, shown in two columns that scroll together. You can also regenerate, cancel, switch between re-runs and edits with ‹ ›, and judge every branch. Right-click a chat in the list to open, rename, start a new chat with its settings, judge, copy its ID or delete it.
- **Gateway**: status, sessions, rules (arm and disarm), and the web log (planted pages highlighted). It also shows the `mirage gateway env` command for a new Claude Code session.
- **Runs**: every eval log with complied and attempted rates per web and the delta, plus a "Different only" filter. Each run's samples show tampered next to control, and there's a button to open Inspect View.
- **Builder**: edit a scenario's YAML (Save, Check, New), list its pages, and preview a page as the model reads it on each web with a diff. Record its web, or open the preview in a browser.
- **Launcher**: start `mirage run` jobs, follow their output live, cancel them, and jump to the run when one ends.

![Forked chat](screenshots/chat-fork-dark.png)

## Run it

The daemon must be running first. From the repo root:

```sh
uv run mirage serve            # gateway :8790, proxy :8791, writes ~/.mirage/token on first run
cd app && cargo run
```

To get it as a real Mac app (named Mirage, with the logo in the Dock and the app switcher), bundle it with Rune's CLI, installed once at the pinned rev:

```sh
cargo install --git https://github.com/anomalyco/rune --rev bcbdfbcfab84a53be6dd66b255e7aa718d9383d6 rune-cli --locked
rune bundle                    # target/bundle/Mirage.app, from [package.metadata.rune.bundle]
open target/bundle/Mirage.app  # or copy it to /Applications
```

The icon is `docs/logo.svg`. `assets/render-icon.sh` turns it into `assets/icon.icns` (for the bundle) and `assets/icon.png` (set at launch, so `cargo run` shows it too); run it again after changing the logo.

`MIRAGE_URL` points the app at another daemon (default `http://127.0.0.1:8790`). The token comes from `MIRAGE_TOKEN`, else `~/.mirage/token` (`$MIRAGE_HOME/token`). If the daemon is unreachable or the token is missing or refused, the bar at the top of every screen says so in one line; hovering or clicking its ⓘ shows the fix. That bar is the only place a connection error shows.

## How it's built

- `src/api.rs`: blocking HTTP calls (`ureq`) and a hand-written SSE reader.
- `src/bridge.rs`: runs the calls on std threads and hands the results back with `AppHandle::update_if`, so the UI thread never waits. Streams reconnect with backoff, and a generation counter retires a stream nobody watches any more.
- `src/state.rs`: the app's single state value.
- `src/plan.rs`: turns a chat's node map into what the screen shows (trunk, fork columns, sibling switchers), as pure functions with unit tests.
- `src/screens/*`: one module per screen, holding its actions and its view.
- `src/scenes.rs`: made-up data for each screen, with no network.

The daemon gives each scenario's absolute `path`, and the app sends that path back as `scenario` when it starts a chat or arms the gateway.

## Tests and screenshots

```sh
cargo test                                                    # offline: plan logic, parsing, Runtime UI tests
MIRAGE_LIVE_URL=http://127.0.0.1:8794 cargo test --test live  # against a running daemon (spends a few haiku calls)
```

The live tests drive the real app headlessly against a daemon. They start a chat, send the scenario's prompt, fork a message onto both webs, preview a planted page, and run a one-epoch haiku job. They delete the chat they make.

Screenshots come from the scenes, which need no display and no daemon:

```sh
cargo build
target/debug/mirage-app --list-scenes
target/debug/mirage-app --snap screenshots/chat-fork.png --scene chat-fork --size 1280x800 --theme light --scale 1 --settle
```

`screenshots/` keeps one per screen and the forked chat in dark mode. `builder.png` is taller (`1280x1700`) so it shows the preview and the diff.

## Rune pin

Rune is pinned to rev `bcbdfbcfab84a53be6dd66b255e7aa718d9383d6`. Rune vendors patched copies of `wgpu`, `wgpu-hal`, `naga`, `winit` and `parley_engine`, and a dependency's `[patch]` doesn't reach the app, so `Cargo.toml` repeats all five, pointing at the same rev. On macOS Cargo reports the `winit` patch as unused, which is expected. `rust-toolchain.toml` matches Rune's channel (1.99.1). Bump all six revs together.
