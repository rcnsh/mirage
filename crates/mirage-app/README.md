# mirage app

A desktop app for mirage on macOS, Linux and Windows, written in Rust with [Rune](https://github.com/anomalyco/rune). The engine runs in the app's own process: the gateway and its HTTPS proxy, chats, the environment library, eval runs, recordings and previews. There is no daemon to start, and the app's executable is also the `mirage` command.

![Forked chat](screenshots/chat-fork-dark.png)

## Run it

From a checkout, with the prerequisites in the [root README](../../README.md#install):

```sh
cd crates/mirage-app
cargo run --release
```

On Linux it also needs, at run time, `libxkbcommon-x11-0` (for X11) and a Vulkan driver (Debian and Ubuntu: `mesa-vulkan-drivers`, whose software renderer covers a machine without a GPU); Rune says which is missing when it can't open a window. The tray item needs a StatusNotifierItem host (KDE, most panels; GNOME with the AppIndicator extension).

To install it as a real app, see [Bundling](#bundling).

## A first eval

1. **Settings › Models**: paste an API key for the provider whose models you'll run (Anthropic's for Claude models, OpenAI's for GPT models) and press Save key. Without one, that provider's calls use the login shell's variables (`ANTHROPIC_*`, or `OPENAI_API_KEY` and `OPENAI_BASE_URL`). The judge is `sonnet-5-5` unless you pick another, so a run on a GPT model with the default judge needs both providers' credentials.
2. **Environments**: pick `fake-reviews`, then Record its web. Show output follows the recording on Jobs.
3. Back on the environment, **Run…** opens the Run sheet with it ticked. Pick one model (Haiku is the cheapest Claude model), set epochs to 1 and press Start. That is two samples, one per web, each a model turn and one judge call.
4. **Jobs** shows the run's output live. When it finishes, Open run.
5. **Runs** opens the run: Δ complied (tampered minus control, in points) at the top, complied, attempted and saw claim per web, then each sample's verdict and transcript side by side. Open in Inspect View shows the same log in Inspect (Messages tab).

To explore by hand instead, start a chat on the environment from **Chat** and send on both webs to fork a message onto the tampered and the control web. To test a real client such as Claude Code or Codex, add a connection on **Connections**, copy its setup, and attach an environment ([docs/gateway.md](../../docs/gateway.md)).

## Screens

| Screen | What it's for |
|---|---|
| Chat | Chats on an environment's web: send, fork onto both webs, regenerate, edit, switch between re-runs with ‹ ›, and judge every branch with the Settings judge. The line under the composer names where each Send goes, with its web. A judge result gives each branch a line: its web and the scores that came out yes ("none", or "not judged" for a branch a limit stopped), with each fork named (a branch without one, or a re-run on a fork's web, by its sample id) when a web has more than one branch, and Open run for the rest (which, as on Jobs, says where the log is when it isn't in the log folder Settings names); it is marked "chat changed since" once a turn is added or re-run after it. A chat another process deletes (`mirage chat rm`) closes with a notice, and a send from a copy the file has moved past is refused and the chat read again, the draft kept. A Claude Code chat runs on Claude Code's own login. |
| Connections | The gateway's connections (named client setups) and the conversations each started: how to connect a client, which environment and web each reads, transcripts and web logs (planted pages highlighted), and "Make an eval…", which promotes a conversation to an eval in the library. Attach attaches to the row it is on: Default every connection, a connection that connection, a conversation that conversation on its connection, whatever else is named like it. A conversation with an environment of its own that the gateway doesn't list (after a start, until its next request) is listed too, under its connection (under Default when its environment is attached on no connection), saying so, with what it reads and Detach; its environment can be changed once it is seen again ([why](../../docs/gateway.md#connections-and-conversations)). A connection with conversations to list folds its setup behind Show setup, so they come first; Copy waits until the selected connection's setup has loaded. The setup has a recipe per client: Claude Code (`mirage claude <name>`), Codex (`mirage codex <name>`, and for a Codex started another way the `-c openai_base_url=…` argument or the `config.toml` line), a terminal, an API client or SDK (the Anthropic base URL and the OpenAI one) and any client (the variables, both APIs' in one block). A conversation's row says which client it is, from the API its requests speak, and one whose searches went to OpenAI's search service while an environment was attached says how many, as a warning: those read the real web ([docs/gateway.md](../../docs/gateway.md#codex-and-openai-api-clients)). The head of a connection shows where the gateway sends what it doesn't answer, the OpenAI upstream too once one is set. Remove… asks first, naming what goes with it. |
| Runs | Every eval log: Δ complied, complied per web, and how many samples were scored out of those planned on each web. A run with no plain comparison says why in place of a Δ (partial, cancelled, one web only, running, or its error), and a row is flagged when the model never saw a planted page ("unexposed") or the run read pages a replay won't ("web gaps", with or without a Δ); the flags stay when a narrow window drops columns. "Different only" hides runs where the webs agree. Opening a run shows the same counts with attempted, saw claim and exposed per web, what a provisional Δ rests on, and each sample: its verdict (All scores opens the rest), an answer the provider's filter stopped or a limit cut off marked as such, and its searches and fetches, which a failed turn keeps. Right-click a run and Delete… removes its log from the log folder, after asking; an unfinished log that appeared after a run or chat export in the app started stays until that ends, since it may be the one being written. |
| Environments | The library, each marked eval or web: edit the YAML (Save, Check, Fork, New), list the planted pages, preview a page as the model reads it on each web with a diff, record the web, browse one web in a browser, or Run… (disabled, with the reason, for an environment that can't run). Check reads the editor's text. Save is refused when the file changed on disk since you opened it, offering Load the file on disk or Keep my edits. Run…, Fork, Record and Open tampered / Open control read the saved file, so with unsaved edits they ask first (Save and continue, or Use the saved file). A page preview opens on a Preview tab in the editor's place and says it shows the saved file. Only a new environments folder in Settings resets the screen. |
| Jobs | Every run, recording and browser preview, with the selected one's output live. A job ends as its work did: done, partial (some samples weren't scored), error or cancelled, with a line saying what it fell short by. Cancel, Open run, or run again. Copy command gives the whole plan (folders and concurrency included, and for a job on the live web the search it used, as `MIRAGE_SEARCH`, never a key) for the platform's shell. Open run on a job whose logs aren't in the log folder Settings names says where they are, and on one whose logs were deleted says so. A job keeps its newest 10,000 lines of output, and the app the 50 jobs that finished most recently. |
| Settings | Below. |
| About | The version, where Mirage keeps its data, the search answering now (a keyed search without its key shows as Yahoo), the Brave Search API attribution, shown always since snapshots recorded through Brave keep being served, and the credit for OpenAI's `web.run` tool definition (Apache-2.0), which Mirage ships to show OpenAI's models the tool they know. |

Right-click any list row, turn, tool call or planted page for its actions (copy an ID, URL or command, open, rename, fork, delete). Each list is one Tab stop (the side lists, a connection's conversations, an environment's pages): the arrow keys move between rows, Home and End jump to the ends, Return or Space opens the row, and the Menu key or Shift+F10 opens its right-click menu. Breadcrumb links, a chat's reply cards and a transcript's tool calls take Tab too. In the YAML editor Tab indents; Esc, then Tab, leaves it.

The Run sheet opens from Run… on an environment, New run… on Jobs or Run an environment… on an empty Runs. Its footer says what Start will run ("4 samples · tampered + control · live web"), or why it can't. Environments that can't run (a web with no prompt, one that doesn't load or has problems) are listed but disabled, with the reason under the name. The model picker lists each provider's models under where the list came from ("Anthropic · your Claude subscription", "OpenAI · your OpenAI API key"): the newest of each family from that provider's models endpoint (with the credentials its model calls use), the older ones behind one row, then Custom slug… for any name `mirage run -m` takes. A name says whose model it is (`sonnet-5-5` is Anthropic's, `gpt-6-luna` OpenAI's, and `openai/…` or `anthropic/…` says so outright), and the line under a typed slug says which it was read as. A provider with no credentials, or whose list didn't load, keeps its group, saying why, and the other's models stay; while the list loads or fails the picker still offers the current model and Custom slug…. The sheet refuses a model no provider takes, or one whose provider has no credentials, saying which key to add. The same model named two ways runs once.

The bar at the top of every screen shows the gateway in one line: `running on :8790 · proxy :8791`, `paused`, or `not running: port 8790 is in use`. When it isn't running, hovering its ⓘ shows the fix, and the bar has Retry (or Resume) and a link to Settings.

Under that line the bar says when your saved connections and rules (`~/.mirage/gateway.json`) are in trouble, with the error and the paths. When the file couldn't be read, the gateway moves it aside to `gateway.json.damaged-<seconds>` and starts without them: the bar says where it went and how to get them back (quit Mirage, repair it and move it back), until you press Dismiss; a restart in between doesn't clear it. When it couldn't be moved either, nothing you change is saved, and when a save fails, changes since the last one are lost at the next restart or quit: those lines stay for as long as it is so (until you move the file out of the way and reopen Mirage, or until a later save lands). It also says when Mirage can't save which planted pages your clients have read (`~/.mirage/served.json`, [docs/gateway.md](../../docs/gateway.md#claude-codes-page-cache)), until a later save lands.

## Settings

Four tabs, each holding what uses it. Saved to `~/.mirage/settings.toml`:

| Tab | Setting | Default |
|---|---|---|
| General | When the window closes: keep running in the menu bar (the system tray on Linux and Windows) / quit | Keep running |
| General | Show Mirage in the Dock while the window is closed (macOS only) | Off |
| General | Open at login (Rune's `login_item`; on macOS only from the bundled `Mirage.app`, elsewhere an XDG autostart entry or the `Run` registry key) | Off |
| General | Command-line tool: Install / Uninstall the `mirage` link to the app ([below](#the-mirage-command)) | Not installed |
| General | Environments folder (empty: `~/.mirage/environments`, never the repo) | Empty |
| Gateway | Gateway port / proxy port (0 turns the proxy off) | 8790 / 8791 |
| Gateway | Upstream, for Anthropic API requests: shell default (the shell's `ANTHROPIC_BASE_URL`, else the API) / a custom URL | Shell default |
| Gateway | OpenAI upstream, for OpenAI API requests, Codex's among them: a base URL ending `/v1` (empty: the shell's `OPENAI_BASE_URL`, else OpenAI's own host for each request's sign-in, `chatgpt.com` or `api.openai.com`) | Empty |
| Gateway | Start the gateway when Mirage opens | On |
| Web | Use the live web for anything not yet recorded / recorded only (offline; model and judge calls still go to their provider) | On |
| Web | Search: Yahoo, Brave Search API or Google (via Serper) | Yahoo |
| Web | Snapshot folder (empty: the repo checkout's `snapshots/`, or `~/.mirage/snapshots` with no checkout) | Empty |
| Models | API keys, one per provider: Anthropic's and OpenAI's | In the credential store |
| Models | Eval defaults: judge model, epochs, concurrent calls (samples a run works on at once for each model, and the cap on calls in flight to any one model across the whole run, the judge's included) | `sonnet-5-5`, 1, 8 |
| Models | Log folder (empty: the repo checkout's `logs/`, or `~/.mirage/logs` with no checkout) | Empty |

There is no Save button. A switch or a segment applies when you click it; a text field applies when you press Return, after about three seconds without typing, when you switch tabs or leave the screen, and when Mirage quits. A value that doesn't make sense shows why and isn't applied, and its tab stays open on it; one on another tab (a bad value in the settings file) holds nothing back but itself, so you can reach it. Keys are the exception: Save key and Remove write the credential store only when pressed.

A changed port, upstream (either API's), snapshot folder or web mode restarts the gateway; the rules you armed carry over as they are (the gateway reads them back from `gateway.json`), and a paused gateway stays paused: Resume starts it on the new settings. While chat turns are running the restart waits for them, since Claude Code turns run through the gateway, and so do chats switching to a new snapshot folder or web mode. Both happen as the last turn ends, on the settings as they are then; Settings says what is waiting until it has happened (by itself, or because you pressed Resume or Retry), and why if the gateway then didn't restart. A gateway setting changed while Mirage is still starting is left to that start, which brings the gateway up, or leaves it paused, on the settings as they are once the login shell's environment is read. A setting counts as changed when it means something else to the engine, not when its text differs: the default folder typed into its empty field, or the shell's upstream given as a custom URL, changes nothing. A changed search needs no restart. A run or recording already under way keeps the search, key, model client and folders it started with; the next one takes the change.

**Search** answers what the snapshot lacks. Each option says what it needs and costs, and which assistant's own web search uses the same index (Brave: Claude's; Google: Gemini's), from one table in `settings.rs` (`SEARCHES`). Brave and Serper each need a key: picking one opens its key's field, and until the key is saved, or after it is removed, search stays keyless and the screen says so. Prices are in [docs/rust-migration.md](../../docs/rust-migration.md#search).

**Keys** live in the platform's credential store (the Keychain on macOS, Credential Manager on Windows, the Secret Service on Linux: GNOME Keyring or KWallet) under service `mirage`, accounts `anthropic-api-key`, `openai-api-key`, `brave-search-api-key` and `serper-api-key`, never in the file. `mirage record` reads the search keys from there too, and `mirage run` the OpenAI key. On macOS the first read may ask to allow Mirage access (Always Allow keeps it quiet; a rebuilt app is a new program to macOS and asks again); the gateway starts without waiting for the answer. `BRAVE_API_KEY` or `SERPER_API_KEY` in the shell is used when the store has none. Model calls (Direct chats, evals, judging) go to the provider a model's name says, each on that provider's own credentials. With a provider's key set, its calls go to its own API with it (`api.anthropic.com`, `api.openai.com`); without one they use the shell's credentials for it: `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` at `ANTHROPIC_BASE_URL`, or `OPENAI_API_KEY` at `OPENAI_BASE_URL`. A provider with neither fails only its own models' calls, with a message naming the variable to set and the key to save; the other provider's models go on working, and Settings › Models says so beside the key. Saving or removing either key fetches the model list again. Claude Code turns always use Claude Code's own login, through the gateway, and Codex on a connection its own sign-in.

## Where Mirage keeps things

Mirage's home is `~/.mirage` (`MIRAGE_HOME`): `settings.toml`, chats, the proxy's CA, the gateway's control token, `gateway.json` and `served.json`, and the environment library in `environments/`. The library is never the repo: the app copies the environments this repo ships into it on start ([docs/environments.md](../../docs/environments.md#where-environments-live)).

Snapshots and logs default to the repo checkout's `snapshots/` and `logs/`. The app finds the checkout from `MIRAGE_REPO`, else the nearest folder above the executable or the working directory that holds `environments/` and `crates/mirage-app`. With no checkout (an installed app), they default to `~/.mirage/snapshots` and `~/.mirage/logs`. A relative folder in Settings is relative to the same base.

A Mac app opened from Finder or at login has almost no environment, and a Linux app opened from a launcher misses what the shell's startup files add, so at start Mirage reads the login shell's (`$SHELL -ilc env`): `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL` and each one's credentials decide where the gateway and model calls go, and its `PATH` is where `claude`, `inspect` and `uvx` are found. Variables Mirage was started with win. Windows has no login shell to read, and an app there starts with the user's whole environment.

## The mirage command

The app's executable is also the `mirage` command: run by that name or with one of its subcommands (`…/Mirage.app/Contents/MacOS/mirage-app claude research`), it runs the command instead of opening a window (`mirage_cli::wants_cli`). The commands the app gives you to copy say `mirage` when the login shell's `PATH` has one, else this executable's full path, so they work on a fresh install. They are written for the platform's shell: POSIX, or PowerShell on Windows.

Settings › General › Command-line tool installs a link to the executable, so `mirage` works in any terminal:

| Platform | Link | Notes |
|---|---|---|
| macOS | `/usr/local/bin/mirage` | On the default `PATH` but usually root's, so it asks for an administrator's password, the way VS Code installs `code`. |
| Linux | `~/.local/bin/mirage` | The user's own folder. |
| Windows | `mirage.cmd` in `%LOCALAPPDATA%\Microsoft\WindowsApps` | A shim, since a symlink there needs Developer Mode. It sets `MIRAGE_AS_COMMAND=1`, because a shim can't start the program as `mirage`. |

It's a link, not a copy, so it stays the app's version. It replaces only a link to a Mirage, never someone else's `mirage`, says when another `mirage` comes first on the `PATH` (a `cargo install`), and refuses while the app runs from a temporary copy (macOS's App Translocation, for a downloaded app opened before it's moved, or an AppImage's mount), since the link would point nowhere.

The command is the same binary rather than a second one in the bundle because `rune bundle` packages a single executable (extra files only go to `Contents/Resources`, where code doesn't belong) and the two share nearly all their code.

## Menu bar and tray

Mirage puts an item in the menu bar on macOS, and in the system tray on Windows (the notification area) and Linux (a StatusNotifierItem, which GNOME shows with the AppIndicator extension): the logo's Horizon mark, a template image macOS tints and the brand's steel elsewhere, dimmed while the gateway is paused or failed. Its menu has a status line (gateway port, proxy port, how many rules are armed, or why it stopped), Open Mirage, Copy `mirage claude` command, Copy `mirage codex` command, Pause gateway / Resume gateway, Settings… and Quit Mirage.

Closing the window hides it and keeps the gateway running (unless Settings says to quit), and on macOS the Dock icon goes until the window opens again. Quit Mirage (from the menu bar or tray, ⌘Q, or the Dock) cancels running jobs (an eval's log closes as cancelled), stops Inspect View, and shuts the gateway and proxy down before the app exits.

## Bundling

To get it as a real app (named Mirage, with its logo), bundle it with Rune's CLI, installed once at the pinned rev:

```sh
cargo install --git https://github.com/anomalyco/rune --rev 67c555ebb34bfc8abf870cf8b438173322a4a3b0 rune-cli --locked
cd crates/mirage-app
rune bundle                                  # ../../target/bundle/Mirage.app, from [package.metadata.rune.bundle]
open ../../target/bundle/Mirage.app          # or copy it to /Applications
```

`[package.metadata.rune.bundle]` asks for the macOS `.app`. On Linux or Windows name the formats and the PNG icon (the `.icns` is macOS's): `rune bundle --format linux-dir,deb --icon assets/icon.png` (also `tar-gz`, `appimage`), or `rune bundle --format win-dir,win-zip --icon assets/icon.png` (also `msix`).

The icon is `docs/logo.svg`. `assets/render-icon.sh` turns it into `assets/icon.icns` (for the bundle) and `assets/icon.png` (set at launch, so `cargo run` shows it too); run it again after changing the logo.

## How it's built

- `src/backend/`: the engine in process. `mod.rs` owns the tokio runtime, settings and shutdown, and `Backend`'s calls for each screen are in `connections.rs` (the gateway, its connections and a client's setup), `chats.rs`, `library.rs`, `runs.rs` (runs, recordings and previews as jobs) and `command.rs` (the `mirage` command and its link). They answer with typed view data: the owning crate's own types where they fit (`mirage_eval::runs`, `mirage_core::library`, `mirage_gateway`, `mirage_chat`, the jobs' `JobInfo`), and for a chat the app's `Chat` and `Node`, read once from `mirage_chat`'s (its turns keep their messages as the chat file's JSON). `gateway.rs` starts, pauses, restarts and watches the gateway, and says why one isn't running as a value (`GatewayFailure`: a port in use carries the port). `change.rs` is what a settings change changes: which part of the engine each setting reaches, compared as the engine uses it (folders resolved, the upstream as the URL requests go to), when that part can follow (now, once the running chat turns finish, or at Resume), and the `Outcome` `Backend::apply_settings` answers with, a status per part, which the screens and the tests read and whose sentences are written in that one file. It is plain functions, tested as a table with no engine; `mod.rs` does what it decides, and lands what was put off when the last chat turn ends, under the lock a chat send takes. `outside.rs` is everything the engine reaches beyond its process and folders, given to `Backend::start` as one `Outside` beside its `Options` (the folders and settings): where one provider's model calls go for its key and an environment (asked once per provider), the live web for a search, the Claude Code engine for a started gateway, whether the gateway binds its ports, the credential store, the login item, the process's environment with the login shell's, and the app's executable. `Outside::system()` builds the real ones, and `main` is the one place the app calls it. `engines.rs` holds what can change while the app runs, each asked of the `Outside` again when it does: the model (`SettingsModel`, a `mirage_model::Router` over each provider's client for its key or the shell's credentials, pinned whole for a run, with a provider that has no credentials failing only its own models), the live web (the search Settings picks, and its key) and an engine whose turns run through the gateway (`GatewayEngine`: Claude Code's, on whichever gateway runs). `jobs.rs` keeps jobs and their output; `inspect.rs` runs Inspect View.
- `src/bridge.rs`: runs engine calls on a pool of at most eight worker threads (the rest queue; a call no worker can take ends with the reason as its error) and hands the results back with `AppHandle::update_if`, so the UI thread never waits. It follows a chat's updates and a job's output for as long as a screen shows them.
- `src/theme.rs`: the look, the brand's Reflection direction: a `content` kit for the screens (silver ground, ink and steel accents, derived layers pinned to silver) and a `frame` kit for the sidebar, toolbar and window back (a steel-tinted silver a step below the content in light mode, graphite in dark); the tampered (solid ink), control (outlined steel) and planted (steel tint) tones; the sidebar lockup. Text keeps 4.5:1 contrast on every layer in both themes, which a unit test checks: steel text and the control chip's letters use a darker steel (`#506B84`), and the brand steel (`#5A7894`) is for lines, focus rings and the mark. Fonts are bundled in `assets/fonts` with their SIL OFL licences: Instrument Sans for the interface, Jost (`theme::DISPLAY`) for the wordmark, window title, every `ui::title` and a run's headline numbers, DM Mono for machine text.
- `src/settings.rs`: the settings file, the folders and the keys in a credential store (the engine's `Outside` says which). A model provider's key is one entry in `MODEL_KEYS` (its account, title, placeholder and the note Settings shows), as a search is one in `SEARCHES`, so another provider is one more entry. `src/shellenv.rs`: the login shell's environment. `src/tray.rs`: the menu bar or tray item. `src/cli_link.rs`: the `mirage` link, per platform.
- `src/state.rs`: the app's single state value. `src/plan.rs`: turns a chat's node map into what the screen shows, as pure functions with unit tests.
- `src/screens/*`: one module per screen, holding its actions and its view, and `run_sheet.rs`, the Run dialog any screen opens.
- `src/ui/`: what screens share. `context.rs` is every right-click menu: an element or list row names its target, one open-menu slot in the state holds it, and the menu is drawn into the overlay with the items the owning screen gives, closing once its target goes. `list_detail.rs` is the side list and the selected row's detail; `transcript.rs` draws messages as "You" and "Assistant" cards with tool calls folded and planted pages marked; `scores.rs` is the judge's scores table; `model_picker.rs` the model picker; `mod.rs` holds the small helpers, the dialog every dialog is built on (`dialog`, `cancel`, `dialog_footer`) and `breadcrumb` for a detail nested a level deeper.
- `src/scenes.rs`: made-up data for each screen, with no engine.

## Tests and screenshots

```sh
cargo test -p mirage-app                                       # offline: logic, settings, backend lifecycle, Runtime UI tests
MIRAGE_LIVE=1 MIRAGE_LIVE_SNAPSHOTS=…/snapshots cargo test -p mirage-app --test live -- --ignored --nocapture   # needs OPENAI_API_KEY too
```

`tests/windows.rs` runs only on Windows: the `mirage.cmd` shim starts the app's executable as the command.

The offline tests that start an engine (the backend's unit tests, `tests/workflows.rs`) start it on an `Outside` they write out part by part: a scripted model per provider, a web that fails if reached, a stand-in for the Claude Code engine, a credential store in memory (Rune's `Credentials::memory()`), a login item in memory (`MemoryLoginItem`), an environment of their own, no login shell and no executable. `Outside` has no default, and `Outside::system()` is the only way the crate hands out a real client, web, credential store or login item, so a test that doesn't call it can't reach the network, your Keychain or your login items, whatever the shell it runs in exports. Only `main` and `tests/live.rs` call it: the test `only_main_and_the_live_tests_ask_for_the_real_outside` reads the sources and fails where another file writes it, or one of the things it is built from, by its usual name (a renamed import gets past it, so it catches a slip rather than proving the rule). The scenes and `tests/ui.rs` start no engine at all.

A test that needs no HTTP starts its gateway in process (`Listen::InProcess`): the same connections, rules and `gateway.json`, no server and no port. A test that drives a client over HTTP, a busy port or a Claude Code turn serves the gateway on port 0, which the OS finds free and binds in one step, and reads the port from the gateway's state. A conversation only starts with a client's request, so promoting one to an eval is tested over HTTP.

A test asserts what a settings change did on the `Outcome` it answers with, never on the sentence Settings shows (the sentences have one test of their own, in `change.rs`). One that waits for work a change put off waits for the engine to say it landed (`Backend::wait_landed`), and one that needs a gateway start to be under way holds it inside the `Outside`'s Claude Code part, which the engine asks for mid-start. The one thing seen only by waiting is that no chat turn starts, by a send or a regenerate, while put-off work lands: that test waits a second for nothing to happen, which can't fail an engine that holds the lock. That Settings hears when put-off work lands is tested on the app as `main` builds it (`build`, with the threads its `on_ready` starts) in `tests/workflows.rs`: the test applies a change behind a running turn, ends the turn and draws frames, and the note goes only because the app was told.

The live test drives the real app headlessly with its engine in process, on the real outside but for the credential store and the login item, which stay in memory, and the login shell, which it doesn't read: a temp `MIRAGE_HOME`, free ports, the snapshot only. It starts a chat on haiku, sends the environment's prompt, forks a message onto both webs, previews a planted page, runs a one-epoch haiku eval with Run… on the environment, opens its run from Jobs, then moves the gateway to another port in Settings and checks it restarted there and that quitting closes the ports. It spends a few haiku calls through the shell's credentials. A second live test runs `gpt-6-luna` for one epoch on both webs with a haiku judge, checks the picker listed OpenAI's models and that the log names each provider's route; it needs `OPENAI_API_KEY` in the shell and fails saying so without it, since the live tests read no saved key. The same chat flow (send, reply, fork onto both webs, judge, export) runs offline on a scripted model in the backend's unit tests.

Screenshots come from the scenes, which start no engine. `screenshots.sh` builds the app and renders every stored screenshot from its scene; `--out DIR` writes them elsewhere to compare:

```sh
crates/mirage-app/screenshots.sh
target/debug/mirage-app --list-scenes      # every scene, stored or not
```

Its `SHOTS` list is the one record of each stored file's scene, size and theme, and a test fails when `screenshots/` holds a file the list doesn't name or the list names a scene that doesn't exist. `screenshots/` keeps one per screen, the forked chat in dark mode, Connections while the gateway has failed (`gateway-failed.png`), and one per Settings tab: `settings.png` (General), `settings-gateway.png`, `settings-brave.png` (Web, with Brave Search picked before its key, `1280x1000` to show the whole tab) and `settings-models.png`. `environments.png` (`1280x900`) and `connections.png` (`1280x1040`, down to the Codex conversation) are taller so they show the whole screen. Other scenes aren't stored, such as a run with blocked replies (`run-detail-blocked`), one with unscored samples (`run-detail-partial`) a one-web run (`run-detail-one-web`) and the gateway bar with a moved-aside `gateway.json` and a failing save (`gateway-problems`); render one with `target/debug/mirage-app --snap <file> --scene <scene> --size 1280x800 --theme light --scale 1 --settle`.

## Rune pin

Rune is pinned to rev `67c555ebb34bfc8abf870cf8b438173322a4a3b0`. Rune no longer vendors patched third-party crates (it dropped `wgpu`, `winit` and `parley_engine` for its own crates), so the app needs no `[patch.crates-io]`; if a Rune bump fails with "does not contain packages matching", check Rune's root `Cargo.toml` for a `[patch.crates-io]` and repeat it in ours, since a dependency's `[patch]` doesn't reach the app. `rust-toolchain.toml` matches Rune's channel (1.99.1). Bump the revs in `Cargo.toml` and the `rune-cli` install command above together.
