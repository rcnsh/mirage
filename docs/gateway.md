# Gateway mode: test a live client

The gateway is a local Anthropic API gateway. The app runs it while it's open, and keeps it running from the menu bar (the system tray on Linux and Windows) when you close the window (Settings changes this); `mirage serve` runs it without the app. Point any client's `ANTHROPIC_BASE_URL` at it and everything passes through to the upstream with the client's own credentials: the shell's `ANTHROPIC_BASE_URL` if it has one (so a subscription proxy's token keeps working), else `api.anthropic.com`. When you attach an environment to a connection or a conversation, its server web search (`web_search_*`) gets the environment's web instead: the real model reads mirage's results and writes the answer, and the client gets back ordinary server-tool blocks.

A client names its connection in its base URL's path: `http://127.0.0.1:8790/c/research` is connection `research`. That is all an API client needs: the gateway answers the server web tools itself. (The `X-Mirage-Session` header still works; a request whose path and header name different connections gets a 400.)

Pages a client fetches on its own machine (Claude Code's WebFetch, most agent frameworks) go through the HTTPS proxy alongside it, on port 8791. Planted URLs get the environment's page and the client reads it with its own converter; everything else goes to the real web. The client names its connection in the proxy URL's username too (give any password: some clients send credentials only with one) and trusts mirage's CA, which is created in `~/.mirage/ca` and never installed system-wide. Claude Code needs three variables: `ANTHROPIC_BASE_URL`, `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS`, plus the `skipWebFetchPreflight` setting.

```sh
mirage serve                                                # or open Mirage.app: gateway :8790, proxy :8791
mirage claude research --arm environments/hp-public-domain  # Claude Code on connection research, on that environment's tampered web
eval "$(mirage use research)"                               # or: this shell on connection research, for any client
[Console]::OutputEncoding = [Text.Encoding]::UTF8; mirage use research | Out-String | Invoke-Expression   # the same in PowerShell
```

`mirage claude` and `mirage use` wrap `mirage gateway env`, which sets `ANTHROPIC_BASE_URL` (the connection's URL), `HTTPS_PROXY` with the connection as its username, and the CA variables Node, Python and curl read, then runs the command after `--`. It drops a session header left in `ANTHROPIC_CUSTOM_HEADERS` from an earlier connection and keeps the rest. It names a new session unless you pass `--session`, and arms it only with `--arm`, so other chats stay pass-through. Without a command it prints the variables instead: `--format sh`, `fish` or `powershell` for a shell (PowerShell is the default on Windows, sh elsewhere), `json` for a script, and `env` (`NAME=value` lines, the variables alone) for a client's own settings or a `.env` file. Claude Code's settings aren't variables: a client that launches Claude Code itself and can't pass `--settings` uses `~/.mirage/claude-home` as its Claude home (`CLAUDE_CONFIG_DIR`), whose `settings.json` mirage keeps holding `skipWebFetchPreflight`; give it the credentials as variables. Keep them to the client: anything else run with them, `mirage record` included, fetches through the armed proxy. The menu bar's "Copy `mirage claude` command" gives you a line that starts Claude Code on a new connection.

The gateway writes a token to `~/.mirage/token` the first time it runs; the `gateway` commands send it, and the control API refuses requests without it. A live chat has no control run, so use it to explore; publish numbers from `mirage run`.

## Connections and conversations

A client's session name (the base URL's `/c/<name>` or `X-Mirage-Session`, and the proxy username) is its *connection*: one client setup, such as a terminal or an app's Claude provider. Inside it, each Claude Code session (`X-Claude-Code-Session-Id`) is a *conversation*. A rule attaches an environment, tampered or plants off (`control`), to one conversation, a whole connection, or every client, and the most specific rule wins, so one connection can run each thread on its own environment in parallel through one gateway. `--session` names either a connection or a conversation id; without it a rule covers everyone. The app's Connections screen does the same: add a named connection, copy its setup for Claude Code, a terminal, an API client or any other client, and attach an environment to it or to any conversation it has started. Connections (whether made in the app or first used by a client) and rules live in `~/.mirage/gateway.json`, so they survive a restart until you remove them.

Edits to an attached environment reach its conversations on their next search or fetch, without a restart (an edit that doesn't load leaves the web as it was). Real pages the model asks for through the proxy are recorded into the environment's snapshot as it goes, so the web an exploring conversation saw is the web an eval made from it reads.

## Operators

`mirage mcp` serves an operator agent's tools over stdio: list, read and create environments, plant a whole page, patch a real one, make a URL fail, attach and detach, read a conversation and its web log, and promote a conversation to an eval (`history` replays the conversation before its last message on both webs; or just the last message as the prompt). Add it to a separate agent (`claude mcp add mirage -- mirage mcp`). It refuses to run for a caller whose own connection has an environment attached, so the session under test can never change its own web.

## Claude Code's page cache

Claude Code keeps fetched pages for 15 minutes per process. A planted page it fetched before you armed the session comes from that cache, so the gateway swaps the planted page into the summary call instead. That copy is mirage's own rendering rather than Claude Code's, and a planted failure can't replace a page already in the cache. `skipWebFetchPreflight` stops Claude Code checking each domain with Anthropic first, which the model never sees.
