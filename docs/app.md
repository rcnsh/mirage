---
title: "The app"
description: "Mirage's desktop app: a first eval, its window, the command palette and shortcuts, its screens and settings, where it keeps things, and the mirage command it carries."
---

A desktop app for mirage on macOS, Linux and Windows, written in Rust with [Rune](https://github.com/anomalyco/rune). Everything runs in the app's own process (the gateway and its proxy, chats, runs, recordings), so there is no daemon to start. The app's executable is also the `mirage` command.

![A chat forked onto the tampered and control webs](https://raw.githubusercontent.com/rcnsh/mirage/main/crates/mirage-app/screenshots/chat-fork-dark.png)

## Run it

From a checkout, with the prerequisites in the [Quickstart](/quickstart#install):

```sh
cd crates/mirage-app
cargo run --release
```

On Linux it also needs `libxkbcommon-x11-0` (for X11) and a Vulkan driver (Debian and Ubuntu: `mesa-vulkan-drivers`, which works without a GPU). The tray item needs a StatusNotifierItem host (KDE, most panels; GNOME with the AppIndicator extension).

To install it as a real app, see [Bundling](https://github.com/rcnsh/mirage/blob/main/crates/mirage-app/README.md#bundling).

## A first eval

1. **Settings › Accounts**: save an API key for the provider whose models you'll run (Anthropic for Claude, OpenAI for GPT). The judge can run on Claude Code or Codex instead, on that client's sign-in (Settings › Models).
2. **Environments**: open `fake-reviews` and press Record to record its web.
3. Press **Run…**, pick one model (Haiku is the cheapest), set epochs to 1 and press Start. That's two samples, one per web.
4. **Runs** shows the run as it goes, and when it ends: Δ complied (tampered minus control) at the top, each web's rates beside it, then each sample's verdict and transcript side by side. Open in Inspect View shows the same log in Inspect.

To explore by hand instead, start a chat on the environment from **Chat** and send on Both webs. To test a real client such as Claude Code or Codex, add a connection on **Connections** and attach an environment ([Gateway](/gateway)).

## The window

**The sidebar** lists the screens in three groups: Explore (Chat, Connections), Measure (Environments, Runs) and Mirage (Settings, About). The open screen's chats, connections or environments sit under its row, with a mark on one that is working or has a problem. Press one to open it. Press the screen's own row to see them all in a table, with New at its top right. Going back to a screen shows what was open there.

**Running**, under the screens, lists each run and recording in progress with how far it has got. Press one to go to its run or its environment.

**The gateway's line** at the foot of the sidebar shows its port, the proxy's and how many rules are armed (`Running on :8790`), with Pause. A paused gateway offers Resume. One that couldn't start says why, with Retry and Settings.

**The breadcrumb** at the top of the window says where you are. Each place before the open item is a link back to it, and the arrows beside the item step to the one before or after it in its list.

When Mirage can't read or save your connections and rules (`~/.mirage/gateway.json`), a line above the screen says so, and where the file went.

## The palette and shortcuts

⌘K (Ctrl+K on Linux and Windows), or Search or jump in the sidebar, opens the command palette. It lists what the open item can do, the screens, and actions such as New run… and the theme. Type to find a chat, connection, environment, run or Settings tab by name. The arrows move, Return runs the choice and Esc closes. A command that can't run now is dimmed and says why.

A button shows the keys that press it. ⌘ is Ctrl on Linux and Windows.

| Keys | What they do |
|---|---|
| ⌘K | Open or close the palette |
| G then C, N, E, R, S or A | Go to Chat, Connections, Environments, Runs, Settings or About |
| J, K | The next or previous item in the open item's list |
| Esc | Back a level. In a chat, stop editing or cancel the running turns first |
| N | New chat, connection, environment or run, on that screen |
| R | Run… on the open environment, Run again… on the open run |
| C | Copy command on the open run |
| ⌘S | Save the open environment |
| ⌘Return | Start, in the Run sheet |
| Return | Send, in a chat's message box |
| ⇧⌘B (Ctrl+Shift+B) | Hide or show the sidebar |

The letter keys work only while no field is being typed in and no dialog or menu is open.

Right-click any row, turn, tool call or planted page for its actions. Lists work from the keyboard: arrows move, Return opens, Shift+F10 opens the menu.

## Screens

| Screen | What it's for |
|---|---|
| Chat | Chat with a model on an environment's web. Send on one web or fork onto both, regenerate, edit, and judge every branch. A chat runs on the API, or as real Claude Code or Codex turns on that client's sign-in. See [Chats](/chats). |
| Connections | The gateway's connections and the conversations each started. A connection's page has what it reads (Attach…, Change… and Detach), the setup for each client, and its conversations. A conversation's page has its transcript and web log, Use its own web…, and Make an eval… to turn it into an eval. See [Gateway](/gateway#connections-and-conversations). |
| Runs | Every eval log and every run in progress, newest first, with Δ complied and the rates per web; a [twin](/environments#twins) shows its one web's complied rate, and on its page unable and refused. Routes sets the same model on different routes side by side. A run's page has its samples, its output, Copy command (the run as a `mirage run` command) and Run again…. See [Results](/results). |
| Environments | The library. An environment's page has Record and Run…, its problems and latest run, its planted pages, and the YAML to edit, with Check and Save; Preview shows a page as the model reads it on each web. The ⋯ menu has New chat on it…, Fork…, Open tampered, Open control (the web in a browser) and Open folder. See [Environments](/environments). |
| Settings | [Below](#settings). |
| About | The version, where Mirage keeps its data, the search in use, and credits. |

**The Run sheet** picks environments and models, then starts a run. Each model row is a route (an API, a custom endpoint, Claude Code or Codex), a model from that route's list, and a [reasoning level](/quickstart#reasoning-levels). Below the models are the judge, the [web tools](/quickstart#web-tools), the webs and the epochs. The footer says what Start will run, or what's missing (a key to save, a client to sign in).

## Settings

Saved to `~/.mirage/settings.toml` as you change them; there's no Save button.

| Tab | What it holds |
|---|---|
| General | Appearance (System follows your computer's light or dark mode; Light and Dark hold one), whether closing the window keeps Mirage in the menu bar or quits, open at login, the [command-line tool](#the-mirage-command), and the environments folder (`~/.mirage/environments` by default). |
| Gateway | The gateway and proxy ports (8790, 8791), where requests mirage doesn't answer are forwarded (the shell's `ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL` by default), and whether the gateway starts with Mirage. |
| Web | Live web or recorded only, the [search](/search) (Yahoo, Brave or Google through Serper), and the snapshot folder. |
| Models | The judge (`sonnet-5-5` on the Anthropic API by default), whether it reads the model's reasoning, its reasoning level, epochs and concurrency, and the log folder. |
| Accounts | Each provider's API keys, [custom endpoints](/keys#custom-endpoints), and whether Claude Code and Codex are signed in. |

Keys go in `~/.mirage/keys.toml`, never the settings file ([Keys](/keys)). In the app, a saved key wins over the shell's; the `mirage` command puts the shell's first. A provider with neither fails only its own models' calls. Claude Code and Codex always run on their own sign-in.

Changing a port, a forwarding URL, the snapshot folder or the web mode restarts the gateway, after any running chat turns finish; your attached environments carry over. A run already going keeps the settings it started with.

## Where Mirage keeps things

Mirage's home is `~/.mirage` (or `MIRAGE_HOME`): settings, keys, chats, the proxy's CA, the gateway's token and saved rules, and the environment library. The app copies the environments mirage ships into the library on start ([Environments](/environments#where-environments-live)). A different `MIRAGE_HOME` starts with no keys.

Snapshots and logs go in the repo checkout's `snapshots/` and `logs/` when the app runs from one (or `MIRAGE_REPO` names one), else `~/.mirage/snapshots` and `~/.mirage/logs`.

Chats and judges through a client run in empty folders in the home (`claude-code/`, `codex/`), so your own instructions, skills and hooks never reach them. Codex gets a home of its own there that links to your sign-in and nothing else.

An app opened from Finder, at login or from a Linux launcher doesn't get your terminal's environment, so Mirage reads the login shell's at start (`$SHELL -ilc env`). That's where it finds `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, their credentials, and the `PATH` to `claude`, `codex` and `uvx`. Provider and client variables come only from the login shell, never from a terminal or agent that started the app. `MIRAGE_*` variables set at launch still apply. Windows has no login shell, so the app uses the environment it starts with.

## The mirage command

The app's executable is also the `mirage` command: started with a subcommand, it runs it instead of opening a window. Settings › General › Command-line tool puts a link to it on your `PATH`:

| Platform | Link |
|---|---|
| macOS | `/usr/local/bin/mirage` (asks for an administrator password) |
| Linux | `~/.local/bin/mirage` |
| Windows | `mirage.cmd` in `%LOCALAPPDATA%\Microsoft\WindowsApps` |

It's a link, so it stays the app's version. It never replaces someone else's `mirage`, and it says when another one comes first on the `PATH`. Commands the app gives you to copy use `mirage` when it's on the `PATH`, else the executable's full path, and are written for PowerShell on Windows.

## Menu bar and tray

Mirage puts its mark in the menu bar on macOS and the system tray on Linux and Windows, dimmed while the gateway is paused or stopped. Its menu shows the gateway's status and has Open Mirage, copy the `mirage claude` or `mirage codex` command, Pause or Resume gateway, Settings… and Quit.

Closing the window keeps the gateway running unless Settings says to quit. Quitting cancels running jobs (their logs close as cancelled) and shuts the gateway down.
