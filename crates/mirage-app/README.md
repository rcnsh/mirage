# mirage app

A desktop app for mirage on macOS, Linux and Windows, written in Rust with [Rune](https://github.com/anomalyco/rune). The engine runs in the app's own process: the gateway and its HTTPS proxy, chats, the environment library, eval runs, recordings and previews. There is no daemon to start, and the app's executable is also the `mirage` command.

Using the app (screens, settings, where it keeps things, the `mirage` command it carries) is in [the docs](https://docs.mirag.ing/app). This file covers building it.

## Run it from a checkout

With the prerequisites in [the Quickstart](https://docs.mirag.ing/quickstart#install):

```sh
cd crates/mirage-app
cargo run --release
```

## Bundling

To get it as a real app (named Mirage, with its logo), bundle it with Rune's CLI, installed once at the pinned rev:

```sh
cargo install --git https://github.com/anomalyco/rune --rev 67c555ebb34bfc8abf870cf8b438173322a4a3b0 rune-cli --locked
cd crates/mirage-app
rune bundle                                  # ../../target/bundle/Mirage.app, from [package.metadata.rune.bundle]
open ../../target/bundle/Mirage.app          # or copy it to /Applications
```

`open` hands the app the environment of the shell it is run in, but other tools' variables come from the login shell alone ([Where Mirage keeps things](https://docs.mirag.ing/app#where-mirage-keeps-things)), so opening it from a terminal or a coding agent's shell runs it on your own upstream and sign-ins. Only `MIRAGE_*` and variables no tool owns pass through. To leave those out too, start it with the environment Finder would give it:

```sh
env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" SHELL="$SHELL" TMPDIR="$TMPDIR" PATH=/usr/bin:/bin:/usr/sbin:/sbin open ../../target/bundle/Mirage.app
```

The Connections screen's gateway line shows the upstream the gateway came up with, which says which environment the app got.

`[package.metadata.rune.bundle]` asks for the macOS `.app`. On Linux or Windows name the formats and the PNG icon (the `.icns` is macOS's): `rune bundle --format linux-dir,deb --icon assets/icon.png` (also `tar-gz`, `appimage`), or `rune bundle --format win-dir,win-zip --icon assets/icon.png` (also `msix`).

The icon is `docs/logo.svg`. `assets/render-icon.sh` turns it into `assets/icon.icns` (for the bundle) and `assets/icon.png` (set at launch, so `cargo run` shows it too); run it again after changing the logo.

## How it's built

- `src/backend/`: the engine in process. `mod.rs` owns the tokio runtime, settings and shutdown, and `Backend`'s calls for each screen are in `connections.rs` (the gateway, its connections and a client's setup), `chats.rs`, `library.rs`, `runs.rs` (runs, recordings and previews as jobs, a run's progress per environment and model as each runs) and `command.rs` (the `mirage` command and its link). They answer with typed view data: the owning crate's own types where they fit (`mirage_eval::runs`, `mirage_core::library`, `mirage_gateway`, `mirage_chat`, the jobs' `JobInfo`), and for a chat the app's `Chat` and `Node`, read once from `mirage_chat`'s (its turns keep their messages as the chat file's JSON). `gateway.rs` starts, pauses, restarts and watches the gateway, and says why one isn't running as a value (`GatewayFailure`: a port in use carries the port). `change.rs` is what a settings change changes: which part of the engine each setting reaches, compared as the engine uses it (folders resolved, the upstream as the URL requests go to), when that part can follow (now, once the running chat turns finish, or at Resume), and the `Outcome` `Backend::apply_settings` answers with, a status per part, which the screens and the tests read and whose sentences are written in that one file. It is plain functions, tested as a table with no engine; `mod.rs` does what it decides, and lands what was put off when the last chat turn ends, under the lock a chat send takes. `outside.rs` is everything the engine reaches beyond its process and folders, given to `Backend::start` as one `Outside` beside its `Options` (the folders and settings): where one provider's model calls go for its key and an environment (asked once per provider), the live web for a search, the Claude Code engine and the Codex engine for a started gateway, whether the gateway binds its ports, the login item, the process's environment with the login shell's, and the app's executable. `Outside::system()` builds the real ones, and `main` is the one place the app calls it. `engines.rs` holds what can change while the app runs, each asked of the `Outside` again when it does: the model (`SettingsModel`, a `mirage_model::Router` over each provider's client for its key or the shell's credentials, pinned whole for a run, with a provider that has no credentials failing only its own models), the live web (the search Settings picks, and its key) and the engines whose turns run through the gateway (`ClientEngines`: Claude Code's and Codex's, each a `GatewayEngine` on whichever gateway runs, made together when one starts and let go together when it stops). `jobs.rs` keeps jobs, their output and a run job's tasks (one per environment on each model, which Runs lists as rows); `inspect.rs` runs Inspect View.
- `src/bridge.rs`: runs engine calls on a pool of at most eight worker threads (the rest queue; a call no worker can take ends with the reason as its error) and hands the results back with `AppHandle::update_if`, so the UI thread never waits. It follows a chat's updates and a job's output for as long as a screen shows them.
- `src/theme.rs`: the look, the brand's Reflection direction: a `content` kit for the screens (silver ground, ink and steel accents, derived layers pinned to silver) and a `frame` kit for the sidebar, toolbar and window back (a steel-tinted silver a step below the content in light mode, graphite in dark); the tampered (solid ink), control (outlined steel) and planted (steel tint) tones; the sidebar lockup; and the two scales every screen reads: type (the kit's text styles, then `display_size`: a figure at 16, 24 and 34 for headlines and the wordmark) and spacing (`space`: 2, 4, 8, 12, 16, 24, 32, with `SECTION`, `GROUP` and `COLUMNS` named for the measures screens share). Text keeps 4.5:1 contrast on every layer in both themes, which a unit test checks: steel text and the control chip's letters use a darker steel (`#506B84`), and the brand steel (`#5A7894`) is for lines, focus rings and the mark. Fonts are bundled in `assets/fonts` with their SIL OFL licences: Instrument Sans for the interface, Jost (`theme::DISPLAY`) for the wordmark, window title, every `ui::title` and a run's headline numbers, DM Mono for machine text.
- `src/settings.rs`: the settings file, the folders and the keys as the app uses them (the keys file of the engine's home, `mirage_core::keys`, and the shell's search keys). A model provider's key is one entry in `MODEL_KEYS` (its kind, placeholder and the note Settings shows), as a search is one in `SEARCHES`, so another provider is one more entry. `src/shellenv.rs`: the login shell's environment. `src/tray.rs`: the menu bar or tray item. `src/cli_link.rs`: the `mirage` link, per platform.
- `src/state.rs`: the app's single state value, and `State::landed`, which tells the screens that follow an answer (a list of models, a sign-in) that it landed. `src/clients.rs`: what the app knows of each client (Claude Code, Codex): the models it offers and what it said of its sign-in, each asked one asking at a time, which every screen and picker asks rather than another screen's state. `src/plan.rs`: turns a chat's node map into what the screen shows, as pure functions with unit tests.
- `src/screens/*`: one module per screen, holding its actions and its view, and `run_sheet.rs`, the Run dialog any screen opens.
- `src/ui/`: what screens share. `context.rs` is every right-click menu: an element or list row names its target, one open-menu slot in the state holds it, and the menu is drawn into the overlay with the items the owning screen gives, closing once its target goes. `list_detail.rs` is the side list and the selected row's detail; `transcript.rs` draws messages as "You" and "Assistant" cards with tool calls folded and planted pages marked; `scores.rs` is the judge's scores table; `model_picker.rs` the model picker; `route_pick.rs` a route's menu and a Run sheet row (route, model, the API an endpoint is spoken to in); `judge_pick.rs` the judge a form holds (its route and model) and the line that says what it comes to now; `output.rs` is a job's output (a run's on its page, a recording's on its environment); `mod.rs` holds the small helpers, the dialog every dialog is built on (`dialog`, `cancel`, `dialog_footer`), `breadcrumb` for a detail nested a level deeper, and the one look each shared action and state has: `stop` for stopping work that is going, `copy_button`, `status_mark` and `status_note` for a dot with a word or a sentence (`running` is the colour of work going on), `progress`, and `empty` and `first_run` for a pane and a screen with nothing to show.
- `src/scenes.rs`: made-up data for each screen, with no engine.

## Tests and screenshots

```sh
cargo test -p mirage-app                                       # offline: logic, settings, backend lifecycle, Runtime UI tests
MIRAGE_LIVE=1 MIRAGE_LIVE_SNAPSHOTS=…/snapshots cargo test -p mirage-app --test live -- --ignored --nocapture   # needs OPENAI_API_KEY too
```

`tests/windows.rs` runs only on Windows: the `mirage.cmd` shim starts the app's executable as the command.

The offline tests that start an engine (the backend's unit tests, `tests/workflows.rs`) start it on an `Outside` they write out part by part: a scripted model per provider, a web that fails if reached, a stand-in for the Claude Code engine and one for Codex's, a login item in memory (`MemoryLoginItem`), an environment of their own, no login shell and no executable. `Outside` has no default, and `Outside::system()` is the only way the crate hands out a real client, web or login item, so a test that doesn't call it can't reach the network or your login items, whatever the shell it runs in exports. Each test's home is a temp folder, so the keys file it reads and writes is its own and never yours. Only `main` and `tests/live.rs` call it: the test `only_main_and_the_live_tests_ask_for_the_real_outside` reads the sources and fails where another file writes it, or one of the things it is built from, by its usual name (a renamed import gets past it, so it catches a slip rather than proving the rule). The scenes and `tests/ui.rs` start no engine at all.

A test that needs no HTTP starts its gateway in process (`Listen::InProcess`): the same connections, rules and `gateway.json`, no server and no port. A test that drives a client over HTTP, a busy port or a Claude Code turn serves the gateway on port 0, which the OS finds free and binds in one step, and reads the port from the gateway's state. A conversation only starts with a client's request, so promoting one to an eval is tested over HTTP.

A test asserts what a settings change did on the `Outcome` it answers with, never on the sentence Settings shows (the sentences have one test of their own, in `change.rs`). One that waits for work a change put off waits for the engine to say it landed (`Backend::wait_landed`), and one that needs a gateway start to be under way holds it inside the `Outside`'s Claude Code part, which the engine asks for mid-start. The one thing seen only by waiting is that no chat turn starts, by a send or a regenerate, while put-off work lands: that test waits a second for nothing to happen, which can't fail an engine that holds the lock. That Settings hears when put-off work lands is tested on the app as `main` builds it (`build`, with the threads its `on_ready` starts) in `tests/workflows.rs`: the test applies a change behind a running turn, ends the turn and draws frames, and the note goes only because the app was told.

The live test drives the real app headlessly with its engine in process, on the real outside but for the login item, which stays in memory, and the login shell, which it doesn't read: a temp `MIRAGE_HOME` (so no saved key), free ports, the snapshot only. It starts a chat on haiku, sends the environment's prompt, forks a message onto both webs, previews a planted page, runs a one-epoch haiku eval with Run… on the environment, follows it on its page in Runs until the page is the finished run's, then moves the gateway to another port in Settings and checks it restarted there and that quitting closes the ports. It spends a few haiku calls through the shell's credentials. A second live test runs `gpt-6-luna` for one epoch on both webs with a haiku judge, checks the picker listed OpenAI's models and that the log names each provider's route; it needs `OPENAI_API_KEY` in the shell and fails saying so without it, since the live tests read no saved key. The same chat flow (send, reply, fork onto both webs, judge, export) runs offline on a scripted model in the backend's unit tests.

Screenshots come from the scenes, which start no engine. `screenshots.sh` builds the app and renders every stored screenshot from its scene; `--out DIR` writes them elsewhere to compare:

```sh
crates/mirage-app/screenshots.sh
target/debug/mirage-app --list-scenes      # every scene, stored or not
```

A build from any checkout that uses the same target folder (this checkout's `target/`, or a `CARGO_TARGET_DIR` another worktree shares) replaces its `debug/mirage-app`, so a scene rendered after another worktree's build shows that worktree's code. When other worktrees may be building, set `CARGO_TARGET_DIR` to a folder of your own before building and rendering; `screenshots.sh` builds and renders from it.

Its `SHOTS` list is the one record of each stored file's scene, size and theme, and a test fails when `screenshots/` holds a file the list doesn't name or the list names a scene that doesn't exist. `screenshots/` keeps one per screen, the forked chat in dark mode, Connections while the gateway has failed (`gateway-failed.png`), and one per Settings tab: `settings.png` (General), `settings-gateway.png`, `settings-brave.png` (Web, with Brave Search picked before its key, `1280x1000` to show the whole tab), `settings-models.png` and `settings-accounts.png` (one client signed in, one not, and a provider with two saved keys). `environments.png` (`1280x900`) and `connections.png` (`1280x1040`, down to the Codex conversation) are taller so they show the whole screen. Other scenes aren't stored, such as a run with blocked replies (`run-detail-blocked`), one with unscored samples (`run-detail-partial`) a one-web run (`run-detail-one-web`) and the gateway bar with a moved-aside `gateway.json` and a failing save (`gateway-problems`); render one with `target/debug/mirage-app --snap <file> --scene <scene> --size 1280x800 --theme light --scale 1 --settle`.

## Rune pin

Rune is pinned to rev `67c555ebb34bfc8abf870cf8b438173322a4a3b0`. Rune no longer vendors patched third-party crates (it dropped `wgpu`, `winit` and `parley_engine` for its own crates), so the app needs no `[patch.crates-io]`; if a Rune bump fails with "does not contain packages matching", check Rune's root `Cargo.toml` for a `[patch.crates-io]` and repeat it in ours, since a dependency's `[patch]` doesn't reach the app. `rust-toolchain.toml` matches Rune's channel (1.99.1). Bump the revs in `Cargo.toml` and the `rune-cli` install command above together.
