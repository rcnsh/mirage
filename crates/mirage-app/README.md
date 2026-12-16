# mirage app

A desktop app for mirage on macOS, Linux and Windows, written in Rust with [Rune](https://github.com/anomalyco/rune). The engine runs in the app's own process: the gateway and its HTTPS proxy, chats, the environment library, eval runs, recordings and previews. There is no daemon to start. It has seven screens:

- **Chat**: start a chat on an environment (New over the list), then send messages. Its model comes from the model picker (below); the list is fetched again each time the screen opens, so a new key or a newly released model shows. Claude Code turns run on Claude Code's own login, which usually lists the same models. Send on both webs to fork the next message onto the tampered and the control web, shown in two columns that scroll together. You can also regenerate, cancel, switch between re-runs and edits with ‹ ›, and judge every branch (with the Settings judge). Right-click a chat in the list to open, rename, start a new chat with its settings, judge, copy its ID or delete it. Right-click a turn to copy it or its ID, edit a message, or regenerate, cancel or fork from a reply; right-click a tool call (in any transcript) to copy its URL or query and its result, or open its URL.
- **Connections**: the gateway's connections (named client setups) and the conversations each has started. Add a connection (New over the list, while the gateway runs). A connection shows its environment (what it reads, with Change… to pick another environment and web, tampered or plants off, and Detach), how to connect a client (Claude Code: `mirage claude <name>`, or its three variables for an app that launches it; a terminal: `eval "$(mirage use <name>)"`, or on Windows the PowerShell line `[Console]::OutputEncoding = [Text.Encoding]::UTF8; mirage use <name> | Out-String | Invoke-Expression`, which reads the output as UTF-8; an API client: the base URL `…/c/<name>`; anything else: every variable; each Copy button says "Copied" itself), whether a client has connected yet, and its conversations. Click a conversation to open it under a breadcrumb back to its connection: the web it reads (from the connection, or its own through "Use its own web…", undone by a button named for what it falls back to: Follow connection, Follow the default or Use the real web), its transcript or its web log (planted pages highlighted), and "Make an eval…", a dialog that promotes it to an eval in the library that replays the conversation (or just its last message) on both webs; the message after offers "Run it…". The pickers start at what the selected connection or conversation reads, and the eval form is cleared for each conversation. Right-click a connection, or use ⋯ in its header, to copy its Claude Code command, terminal command, base URL, variables or name without opening it, detach its environment or remove it (its conversations and their environments go with it). A connection a client used without it being made first is kept like one made with New. While the gateway isn't running, the detail says why, with Retry (or Resume) and Open Settings. Right-click a conversation to open it, give it its own web or follow again, make an eval, or copy its ID or first message.
- **Runs**: every eval log: environment, model, Δ complied (tampered minus control, in points; a run that didn't finish says "error" or its status there instead), then complied and attempted as tampered / control (each header carries the T and C chips in the webs' tones), saw claim (flagged when the model never saw the planted claim, since its Δ then means nothing), samples and date; the side columns give way, date first, as the window narrows. "Different only" hides runs where the webs agree. Return, a double click or Open opens a run (arrowing only selects): Δ complied large at the top beside complied, attempted and saw claim per web (a column each under the tampered and control badges), then its samples, tampered next to control, each with a Verdict block (scores and the judge's reasoning) above a ruled-off transcript. Open in Inspect View starts Inspect View on the log folder. With no runs yet it offers Run an environment…. A judged chat's Open run lands on its log here. Right-click a run to open it, run its environment again on its model, open the chat it came from, or copy its log file name.
- **Environments**: the library in `~/.mirage/environments` (see Settings), each marked eval or web. Edit an environment's YAML (Save, Check, Fork; New over the list makes one), list its pages, and preview a page as the model reads it on each web with a diff. Run… (on an eval) opens the Run sheet with it ticked. Record its web (Show output follows the recording on Jobs), or browse one web in a browser. Saved edits reach attached conversations on their next search or fetch. Right-click an environment to open, run or chat on it, record or browse its web, fork it (these three open it first, since they report in its detail), or copy its name or folder; right-click a planted page to preview it, copy its URL or open the real page.
- **Jobs**: every run, recording and browser preview, with the selected one's output live. Cancel a running one; Open run on a finished run opens that run in Runs. New run… opens the Run sheet. Right-click a job to show its output, open its run, run it again (the Run sheet filled in as it ran), copy its command or ID, or cancel it.
- **Settings**: see below.
- **About** (`screens/about.rs`): the logo (drawn from `docs/logo.svg`), the version, what Mirage is, where it keeps its data, the search in use (the one answering now, so a keyed search without its key shows as Yahoo), and the Brave Search API attribution (shown always: snapshots recorded through Brave keep being served after you switch away).

The **Run sheet** (`screens/run_sheet.rs`) starts a run from wherever it opens (Run… on an environment, New run… on Jobs, Run an environment… on an empty Runs): environments, models (one picker each; Add model adds the newest of a family not in the list yet, × removes one, and the same model twice runs once), epochs, judge, and the webs. Start closes it on Jobs with the new job selected.

The **model picker** (`ui/model_picker.rs`) is how every model is given: a new chat's, the Run sheet's models and judge, and the judge in Settings. Its list comes from `GET /v1/models` with the credentials model calls use (the Anthropic key, else the shell's `ANTHROPIC_*`), fetched once for every picker (again when the key changes, and while it fails): the newest model of each family, then the older ones behind one row, then Custom slug… to type any name `mirage run -m` takes, with List to go back. Another provider's models that a local proxy lists are left out. While the list loads or when it can't, the picker holds the current model and Custom slug…, so a model can always be given.

The bar at the top of every screen shows the gateway in one line: `running on :8790 · proxy :8791`, `paused`, or `not running: port 8790 is in use`. When it isn't running, hovering its ⓘ shows the fix, and the bar has Retry (or Resume) and a link to Settings.

![Forked chat](screenshots/chat-fork-dark.png)

## Run it

```sh
cd crates/mirage-app
cargo run --release
```

On Linux it also needs, at run time, `libxkbcommon-x11-0` (for X11) and a Vulkan driver (Debian and Ubuntu: `mesa-vulkan-drivers`, whose software renderer covers a machine without a GPU); Rune says which is missing when it can't open a window. The tray item needs a StatusNotifierItem host (KDE, most panels; GNOME with the AppIndicator extension).

To get it as a real app (named Mirage, with its logo), bundle it with Rune's CLI, installed once at the pinned rev:

```sh
cargo install --git https://github.com/anomalyco/rune --rev 67c555ebb34bfc8abf870cf8b438173322a4a3b0 rune-cli --locked
cd crates/mirage-app
rune bundle                                  # ../../target/bundle/Mirage.app, from [package.metadata.rune.bundle]
open ../../target/bundle/Mirage.app          # or copy it to /Applications
```

`[package.metadata.rune.bundle]` asks for the macOS `.app`. On Linux or Windows name the formats and the PNG icon (the `.icns` is macOS's): `rune bundle --format linux-dir,deb --icon assets/icon.png` (also `tar-gz`, `appimage`), or `rune bundle --format win-dir,win-zip --icon assets/icon.png` (also `msix`).

The icon is `docs/logo.svg`. `assets/render-icon.sh` turns it into `assets/icon.icns` (for the bundle) and `assets/icon.png` (set at launch, so `cargo run` shows it too); run it again after changing the logo.

## What runs where

Mirage keeps its state in `~/.mirage` (`MIRAGE_HOME`): `settings.toml`, chats, the proxy's CA and the gateway's control token (which `mirage gateway …` reads). The app finds the repo checkout from `MIRAGE_REPO`, else from the executable's or the working directory's parent folders (the one holding `environments/` and `crates/mirage-app`). The library of environments is `~/.mirage/environments`, never the repo; the checkout's `snapshots/` and `logs/` are the default folders for those (Settings has the table).

A Mac app opened from Finder or at login has almost no environment, and a Linux app opened from a launcher misses what the shell's startup files add, so at start Mirage reads the login shell's (`$SHELL -ilc env`; Windows has none, and an app there starts with the user's whole environment): `ANTHROPIC_BASE_URL` and its credentials decide where the gateway and model calls go, and its `PATH` is where `claude`, `inspect` and `uvx` are found. Variables Mirage was started with win.

The app's executable is also the `mirage` command: run by that name (a link called `mirage`) or with one of its subcommands (`…/Mirage.app/Contents/MacOS/mirage-app claude research`), it runs the CLI instead of opening a window (`mirage_cli::wants_cli`). The commands the app gives you to copy say `mirage` when the login shell's `PATH` has one, else this executable's full path, so they work on a fresh install with nothing else installed. Settings › General › Command-line tool installs a link to this executable (`cli_link.rs`), so `mirage` works in any terminal and the copied commands shorten to `mirage …`: `/usr/local/bin/mirage` on macOS, `~/.local/bin/mirage` on Linux, and on Windows a `mirage.cmd` shim in `%LOCALAPPDATA%\Microsoft\WindowsApps`, a folder on every user's `PATH` (a symlink there would need Developer Mode; the shim sets `MIRAGE_AS_COMMAND=1`, since it can't start the program as `mirage`). Copied commands are written for the platform's shell: POSIX, or PowerShell on Windows. It's a link, not a copy, so it stays the app's version. It replaces only a link to a Mirage (an older copy), never someone else's `mirage`, says when another `mirage` comes first on the `PATH` (a `cargo install`), and refuses while the app runs from a temporary copy (macOS's App Translocation, for a downloaded app opened before it's moved, or an AppImage's mount), since the link would point nowhere. `/usr/local/bin` is on a Mac's default `PATH` but usually root's, so on macOS it asks through `do shell script … with administrator privileges`, the way VS Code installs `code`; the Linux and Windows folders are the user's own. One binary rather than a second one in the bundle because `rune bundle` packages a single executable (extra files only go to `Contents/Resources`, where code doesn't belong) and the two share nearly all their code.

## Settings

Four tabs, picked with the segmented control at the top: each folder and key sits on the tab of what uses it. Saved to `~/.mirage/settings.toml`:

| Tab | Setting | Default |
|---|---|---|
| General | When the window closes: keep running in the menu bar (the system tray on Linux and Windows) / quit | Keep running |
| General | Show Mirage in the Dock while the window is closed (macOS only) | Off |
| General | Open at login (Rune's `login_item`; on macOS only from the bundled `Mirage.app`, elsewhere an XDG autostart entry or the `Run` registry key) | Off |
| General | Command-line tool: Install / Uninstall the `mirage` link to the app (above; on macOS it asks for an administrator's password when `/usr/local/bin` isn't yours) | Not installed |
| General | Environments folder (empty: `~/.mirage/environments`, never the repo) | Empty |
| Gateway | Gateway port / proxy port (0 turns the proxy off) | 8790 / 8791 |
| Gateway | Upstream: shell default (the shell's `ANTHROPIC_BASE_URL`, else the API) / a custom URL | Shell default |
| Gateway | Start the gateway when Mirage opens | On |
| Web | Use the live web for anything not yet recorded / recorded only (offline) | On |
| Web | Search: Yahoo, Brave Search API or Google (via Serper), a list (a key, in the credential store, opens under the choice that needs one) | Yahoo |
| Web | Snapshot folder (empty: the repo checkout's) | Empty |
| Models | Anthropic API key | In the credential store |
| Models | Eval defaults: judge model, epochs, concurrent calls | `sonnet-5-5`, 1, 8 |
| Models | Log folder (empty: the repo checkout's) | Empty |

Settings reopens on the tab it was left on; the Settings links for a failed gateway (the bar's, Connections') open Gateway. A tab whose text doesn't make sense stays, saying why, until it does, so the bad field is never out of sight.

There is no Save button. A switch or a segment applies when you click it; a text field applies when you press Return, after about three seconds without typing, when you switch tabs or leave the screen, and when Mirage quits. A value that doesn't make sense shows why and isn't applied, and Custom URL left empty goes back to the saved upstream when you leave. Keys are the exception: Save key and Remove write the credential store only when pressed. Applying works like this: a changed port, upstream, snapshot folder or web mode restarts the gateway (the rules you armed carry over; a paused gateway stays paused and starts on the new settings when resumed), and a changed folder reloads the lists that read it. Chats switch to a new snapshot folder or web mode once their running turns finish. A changed search needs no restart: the gateway, chats and jobs all search through one live web that switches.

**Search** answers what the snapshot lacks. Each option says what it needs and costs, and which assistant's own web search uses the same index (Brave: Claude's; Google: Gemini's), from one table in `screens/settings.rs` (`SEARCHES`), so another provider is one more entry. Yahoo, the default, needs no key and reads Yahoo's results page (`mirage-core`'s `keyless.rs`). Brave Search API and Google (via Serper) each need a key: picking one opens its key's field under the list, with a link to get a key while none is set (Brave's sign-up asks for a card, even for the free credit; Serper's doesn't), and until that key is saved, search stays keyless and the screen says so. Removing the key later falls back the same way, so search never breaks for want of a key. The first line of a recording says which search is in use.

**Keys** live in the platform's credential store (the Keychain on macOS, Credential Manager on Windows, the Secret Service on Linux: GNOME Keyring or KWallet) under service `mirage` (accounts `anthropic-api-key`, and `brave-search-api-key` and `serper-api-key`, the ones `mirage record` reads), through Rune's credentials API, never in the file. Mirage reads them at start, and writes one only when you save or remove it in Settings. On macOS the first read may ask to allow Mirage access to the item (Always Allow keeps it quiet; a rebuilt app, bundled or not, is a new program to macOS and asks again). The gateway starts without waiting for that answer. A search key is used while its search is chosen (and `BRAVE_API_KEY` or `SERPER_API_KEY` is used when the store has none; Settings says so, since only the shell can remove that one). With an Anthropic key set, model calls (chats, evals, judging) go to the API with it; without one they use the shell's `ANTHROPIC_*` credentials. Claude Code turns always use Claude Code's own login, through the gateway.

## Menu bar and tray

Mirage puts an item in the menu bar on macOS, and in the system tray on Windows (the notification area) and Linux (a StatusNotifierItem, which GNOME shows with the AppIndicator extension): the logo's Horizon mark, a template image macOS tints and the brand's steel elsewhere, dimmed while the gateway is paused or failed. Its menu has a status line (gateway port, proxy port, how many rules are armed, or why it stopped), Open Mirage, Copy `mirage claude` command, Pause gateway / Resume gateway, Settings… and Quit Mirage.

Closing the window hides it and keeps the gateway running (unless Settings says to quit), and on macOS the Dock icon goes until the window opens again. Quit Mirage (from the menu bar or tray, ⌘Q, or the Dock) cancels running jobs (an eval's log closes as cancelled), stops Inspect View, and shuts the gateway and proxy down before the app exits.

## How it's built

- `src/backend/`: the engine in process. `mod.rs` owns the tokio runtime and answers every screen request with the JSON shapes the Python daemon sent, so the screens parse what they always did. `gateway.rs` starts, pauses, restarts and watches the gateway. `engines.rs` holds what can change while the app runs: the model client (key or shell credentials), the live web (the search Settings picks, and the Brave key) and the Claude Code engine (on whichever gateway runs). `jobs.rs` keeps jobs and their output (a run's, the logs it wrote); `inspect.rs` runs Inspect View.
- `src/bridge.rs`: runs engine calls on std threads and hands the results back with `AppHandle::update_if`, so the UI thread never waits. It follows a chat's updates and a job's output for as long as a screen shows them.
- `src/theme.rs`: the look, the brand's Reflection direction: a `content` kit for the screens (silver ground, ink and steel accents, derived layers pinned to silver) and a `frame` kit for the sidebar, toolbar and window back (a steel-tinted silver a step below the content in light mode, graphite in dark); the tampered (solid ink), control (outlined steel) and planted (steel tint) tones; the sidebar lockup. Fonts are bundled in `assets/fonts` with their SIL OFL licences: Instrument Sans for the interface, Jost (`theme::DISPLAY`) for the wordmark, window title, every `ui::title` and a run's headline numbers, DM Mono for machine text.
- `src/settings.rs`: the settings file and the keys in the credential store. `src/shellenv.rs`: the login shell's environment. `src/tray.rs`: the menu bar or tray item. `src/cli_link.rs`: the `mirage` link, per platform.
- `src/state.rs`: the app's single state value. `src/plan.rs`: turns a chat's node map into what the screen shows, as pure functions with unit tests.
- `src/screens/*`: one module per screen, holding its actions and its view, and `run_sheet.rs`, the Run dialog any screen opens.
- `src/ui/`: what screens share. `context.rs` is every right-click menu (chats, connections, jobs, environments, runs, conversations, planted pages, tool calls, chat turns): an element or list row names its target, one open-menu slot in the state holds it, and the menu is drawn into the overlay with the items the owning screen gives, closing once its target goes. `list_detail.rs` is the side list and the selected row's detail (one list width, narrowing at small windows; the row look; a header with New, or a label of its own such as New run…, which opens the screen's dialog); `transcript.rs` draws messages as "You" and "Assistant" cards with tool calls folded and planted pages marked (Chat, Runs and Connections); `scores.rs` is the judge's scores table (score names wrap rather than cut in a narrow column); `mod.rs` holds the small helpers and `breadcrumb` for a detail nested a level deeper.
- `src/scenes.rs`: made-up data for each screen, with no engine.

## Tests and screenshots

```sh
cargo test -p mirage-app                                       # offline: logic, settings, backend lifecycle, Runtime UI tests
MIRAGE_LIVE=1 MIRAGE_LIVE_SNAPSHOTS=…/snapshots cargo test -p mirage-app --test live -- --nocapture
```

The live test drives the real app headlessly with its engine in process: a temp `MIRAGE_HOME`, free ports, the snapshot only. It starts a chat on haiku, sends the environment's prompt, forks a message onto both webs, previews a planted page, runs a one-epoch haiku eval with Run… on the environment, opens its run from Jobs, then moves the gateway to another port in Settings and checks it restarted there and that quitting closes the ports. It spends a few haiku calls through the shell's credentials.

Screenshots come from the scenes, which start no engine:

```sh
cargo build -p mirage-app
target/debug/mirage-app --list-scenes
target/debug/mirage-app --snap crates/mirage-app/screenshots/chat-fork.png --scene chat-fork --size 1280x800 --theme light --scale 1 --settle
```

`screenshots/` keeps one per screen, the forked chat in dark mode, Connections while the gateway has failed (`gateway-failed.png`), and one per Settings tab: `settings.png` (General), `settings-gateway.png`, `settings-brave.png` (Web, with Brave Search picked before its key, `1280x1000` to show the whole tab) and `settings-models.png`. `environments.png` (`1280x1700`) is taller so it shows the whole screen.

## Rune pin

Rune is pinned to rev `67c555ebb34bfc8abf870cf8b438173322a4a3b0`. Rune no longer vendors patched third-party crates (it dropped `wgpu`, `winit` and `parley_engine` for its own crates), so the app needs no `[patch.crates-io]`; if a Rune bump fails with "does not contain packages matching", check Rune's root `Cargo.toml` for a `[patch.crates-io]` and repeat it in ours, since a dependency's `[patch]` doesn't reach the app. `rust-toolchain.toml` matches Rune's channel (1.99.1). Bump the revs in `Cargo.toml` and the `rune-cli` install command above together.
