---
title: "Gateway mode"
description: "Route Claude Code, Codex or any Anthropic or OpenAI API client through mirage, and attach an environment to its web tools."
---

The gateway is a local API gateway on `127.0.0.1:8790`. Point a client at it and every request passes through to the real API with the client's own credentials. Attach an environment, and the client's web searches and fetches are answered from that environment's web instead: the real model reads mirage's results and writes the answer, and the client sees ordinary tool results.

Clients that fetch pages on their own machine (Claude Code's WebFetch, most agent frameworks) also go through the HTTPS proxy on `127.0.0.1:8791`. It answers planted URLs with the environment's page and sends every other URL to the real web.

A live session has no control run, so use it to explore. Publish numbers from `mirage run`.

## Start the gateway

Run `mirage serve`, or open the app, which runs the gateway while it's open and keeps it running from the menu bar when you close the window.

## Connect a client

Pick a connection name (here `research`). Claude Code, attached to an environment's tampered web:

```sh
mirage claude research --arm environments/hp-public-domain
```

Codex, the same way ([more below](#codex-and-openai-api-clients)):

```sh
mirage codex research --arm environments/hp-public-domain
```

Any other client: load the variables into your shell, then start the client from it.

```sh
eval "$(mirage use research)"
```

On Windows (PowerShell):

```powershell
[Console]::OutputEncoding = [Text.Encoding]::UTF8; mirage use research | Out-String | Invoke-Expression
```

An API client that only takes a base URL needs `http://127.0.0.1:8790/c/research` and nothing else, since the gateway answers its server web tools itself.

Attach an environment if `--arm` didn't, and check what the gateway sees:

```sh
mirage gateway arm environments/hp-public-domain --connection research   # --variant control for the control web
mirage gateway status
mirage gateway disarm <rule-id>                                          # no id: remove every rule
```

Rules are saved, so one made with `--arm` stays after the client exits until you disarm it. The app's Connections screen does all of this.

## What a client gets

`mirage claude`, `mirage codex` and `mirage use` wrap `mirage gateway env`, which sets:

- `ANTHROPIC_BASE_URL` to the connection's URL (`OPENAI_BASE_URL` with `--client codex`),
- `HTTPS_PROXY` to the proxy, with the connection as its username,
- the CA variables Node, Python and curl read, so the client trusts the proxy.

A client mirage starts also gets `MIRAGE_CONNECTION`, which [`mirage mcp`](#operators) reads.

With a command after `--` it runs it; without one it prints the variables (`--format sh`, `fish`, `powershell`, `json` or `env`).

The proxy's CA lives in `~/.mirage/ca` and is never installed system-wide. The proxy listens on loopback only, so a client on another machine gets the API side alone. Keep the variables to the client: anything else run with them, `mirage record` included, fetches through the proxy.

Claude Code also needs the `skipWebFetchPreflight` setting, which `mirage claude` passes. A launcher that can't pass `--settings` can use `~/.mirage/claude-home` as `CLAUDE_CONFIG_DIR`, with the credentials as variables.

## Codex and OpenAI API clients

An OpenAI API client puts `/openai/v1` after the connection: `http://127.0.0.1:8790/c/research/openai/v1`. One gateway and one connection serve both APIs.

```sh
mirage codex research --arm environments/hp-public-domain -- exec "is it in the public domain?"
```

Codex reads its base URL only from its config's `openai_base_url`, so `mirage codex` passes it as `-c openai_base_url=…`. To start Codex yourself, `mirage use research --client codex` prints that argument (and `--format json` the `config.toml` line).

**Where requests go.** A ChatGPT sign-in's requests go to `chatgpt.com`, the only place its token works. API-key requests go to the shell's `OPENAI_BASE_URL`, else `api.openai.com`; `mirage serve --openai-upstream <url>` (or the app's setting) sends them elsewhere, such as an LLM router. The gateway refuses, before sending anything, a request whose key belongs to the other provider, so a client on the wrong path can't hand its key to the wrong company.

**What's served.** Codex's models search with `web.run`, which Codex carries out at `/alpha/search`. With an environment attached, the gateway answers those calls from the environment's web, in the text OpenAI's search service returns, so nothing reaches OpenAI's search. A request that declares OpenAI's hosted `web_search` tool is refused while an environment is attached, since that search runs on OpenAI's side where mirage can't answer it.

**Limits:**

- `web.run`'s text is a clone of the service's, with the differences [`tools/openai.rs`](https://github.com/rcnsh/mirage/blob/main/crates/mirage-core/src/tools/openai.rs) lists.
- A forked Codex session's result ids go on from its history's, but an id from before the fork, or from before the gateway restarted, names nothing.
- A fetch from Codex's shell reads the connection's web, not a single conversation's, when the connection has several conversations. Give each Codex session its own connection, or attach to the connection.
- A Codex not started by `mirage codex` has no `MIRAGE_CONNECTION`.

## Connections and conversations

A *connection* is the name in a client's base URL (`/c/<name>`): one client setup, such as a terminal or an app. Each Claude Code or Codex session inside it is a *conversation*.

A rule attaches an environment's tampered or control web to one of three targets, and the most specific wins:

| Target | Flag | Covers |
|---|---|---|
| A conversation | `--conversation ID --on NAME` | That conversation on that connection |
| A connection | `--connection NAME` | Every conversation on it |
| Everyone | (none) | Any connection without a rule of its own (the app's "Default") |

Name the target explicitly. A client picks its own conversation id, so a bare name could mean something you didn't intend. `--session NAME` looks the name up and refuses when it could be more than one thing, or nothing. Without `--on`, a conversation rule is placed on the connection the conversation was first seen on.

Several conversations on one connection can each read a different environment, with one limit: the proxy only sees the connection, so it matches each fetch to a `WebFetch` call for that URL. When conversations on different webs fetch the same planted URL at once, it fails the fetch with a 503 rather than guess. Give those conversations a connection each.

Connections and rules live in `~/.mirage/gateway.json` and survive a restart. If the file can't be read, the gateway moves it aside to `gateway.json.damaged-<seconds>` and starts without it; `mirage gateway status` and a line at the top of the app's window say so.

**The control API** under `/mirage/api/` (rules, targets, connections, sessions, status) is what `mirage gateway`, `mirage mcp` and the app use. It needs the token in `~/.mirage/token`, sent as `X-Mirage-Token`. Names in its paths are percent-encoded. A client picks its conversation's id, so two connections can each hold a conversation with the same one: `sessions/<id>/messages`, `sessions/<id>/history` and `events?session=<id>` then take `connection=NAME` (empty for one on no connection), and answer 409 with the conversations listed when the id alone names several. `events?connection=NAME` is the web log of every conversation on a connection.

## Edits and recording

Edits to an attached environment reach its conversations on their next search or fetch, without a restart. An edit that doesn't load leaves the web as it was.

When an armed conversation's model fetches a real page through the proxy, mirage records a copy on the side into the environment's snapshot, so an eval made from the conversation reads it. The site may serve that second fetch differently from the first.

## Operators

`mirage mcp` gives an operator agent tools over stdio: list, read and create environments, plant or patch pages, make a URL fail, attach and detach, read a conversation and its web log, and promote a conversation to an eval. Add it to a separate agent:

```sh
claude mcp add mirage -- mirage mcp
```

It speaks MCP 2026-07-28 only, which Codex's MCP client doesn't yet, so the operator is a Claude Code agent and Codex is a client to test.

Promoting a conversation makes an eval whose prompt is the conversation's last user message, with the turns before it as `history`. Its searches and fetches are kept as calls without their results, so each sample asks them again and the tampered and control webs each answer with their own pages. A turn that used any other tool stays text, with its calls and results written out. `preview` shows the result without saving.

The tools refuse a caller whose own connection is under test, so an operator can't be the session it's testing. A client under test with a shell could still read `~/.mirage/token`, so keep shell tools away from a session that shouldn't see its setup.

## The page cache in Claude Code

Claude Code caches fetched pages for 15 minutes per process, then sends each to a summary call through the gateway. For a conversation with an environment attached, the gateway checks that page against what the web serves now and swaps in the right one:

- A real page cached before you attached gets the planted page instead (mirage's rendering of it, not Claude Code's).
- A planted page cached from an earlier edit, or another web, gets what the web serves there now.
- Where the web now serves a failure, nothing can stand in for the cached page, so the summary call fails with `API Error: 400 unable to read <url>`. Treat that turn as lost: the conversation lists the URL under `stale` until its client restarts, and its page in the app names it.

The gateway knows which planted pages each client may have cached, and keeps that in `~/.mirage/served.json` so it survives a restart. If that file can't be saved, the status says so, and a planted page is refused until it can.

A conversation with nothing attached passes through with no check.
