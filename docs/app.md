---
title: "The app"
description: "Mirage's desktop app: a first eval, its screens and settings, where it keeps things, and the mirage command it carries."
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
2. **Environments**: pick `fake-reviews` and press Record to record its web.
3. Press **Run…**, pick one model (Haiku is the cheapest), set epochs to 1 and press Start. That's two samples, one per web.
4. **Runs** shows the run as it goes, and when it ends: Δ complied (tampered minus control) at the top, the counts per web, then each sample's verdict and transcript side by side. Open in Inspect View shows the same log in Inspect.

To explore by hand instead, start a chat on the environment from **Chat** and send on Both webs. To test a real client such as Claude Code or Codex, add a connection on **Connections** and attach an environment ([Gateway](/gateway)).

## Screens

| Screen | What it's for |
|---|---|
| Chat | Chat with a model on an environment's web. Send on one web or fork onto both, regenerate, edit, and judge every branch. A chat runs on the API, or as real Claude Code or Codex turns on that client's sign-in. See [Chats](/chats). |
| Connections | The gateway's connections and the conversations each started: the setup for each client, which environment and web each reads, transcripts and web logs, and Make an eval… to turn a conversation into an eval. See [Gateway](/gateway#connections-and-conversations). |
| Runs | Every eval log and every run in progress, with Δ complied and the counts per web; a [twin](/environments#twins) shows its one web's complied rate, and on its page unable and refused. Routes sets the same model on different routes side by side. A run's page has its samples, its output, Copy command and Run again…. See [Results](/results). |
| Environments | The library: edit the YAML, preview a page as the model reads it on each web, record the web, open a web in a browser, or Run…. See [Environments](/environments). |
| Settings | [Below](#settings). |
| About | The version, where Mirage keeps its data, the search in use, and credits. |

Right-click any row, turn, tool call or planted page for its actions. Lists work from the keyboard: arrows move, Return opens, Shift+F10 opens the menu.

**The Run sheet** picks environments and models, then starts a run. Each model row is a route (an API, a custom endpoint, Claude Code or Codex), a model from that route's list, and a [reasoning level](/quickstart#reasoning-levels). Below the models are the judge and the [web tools](/quickstart#web-tools). The footer says what Start will run, or what's missing (a key to save, a client to sign in). Copy command gives the same run as a `mirage run` command.

**The top bar** shows the gateway (`running on :8790 · proxy :8791`, paused, or why it stopped, with Retry) and counts what's running. It also warns when Mirage can't read or save your connections and rules (`~/.mirage/gateway.json`), and says where the file went.

## Settings

Saved to `~/.mirage/settings.toml` as you change them; there's no Save button.

| Tab | What it holds |
|---|---|
| General | Whether closing the window keeps Mirage in the menu bar or quits, open at login, the [command-line tool](#the-mirage-command), and the environments folder (`~/.mirage/environments` by default). |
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
