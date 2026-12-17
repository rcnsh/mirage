# Gateway mode: test a live client

The gateway is a local Anthropic API gateway, on `127.0.0.1:8790`. Point a client's `ANTHROPIC_BASE_URL` at it and every request passes through to the upstream with the client's own credentials: the shell's `ANTHROPIC_BASE_URL` if it has one (so a subscription proxy's token keeps working), else `api.anthropic.com`. When you attach an environment, the attached session's server web tools (`web_search_*` and `web_fetch_*`) are answered from the environment's web instead: the real model reads mirage's results and writes the answer, and the client gets back ordinary server-tool blocks.

Clients that fetch pages on their own machine (Claude Code's WebFetch, most agent frameworks) also need the HTTPS proxy on `127.0.0.1:8791`. It answers planted URLs with the environment's page, which the client reads with its own converter, and sends every other URL to the real web.

A live session has no control run, so use it to explore. Publish numbers from `mirage run`.

## Start the gateway

In one terminal, run `mirage serve`, or open the app: it runs the gateway while it's open, and keeps it running from the menu bar (the system tray on Linux and Windows) when you close the window, unless Settings says to quit.

## Connect a client

In a second terminal, pick a connection name (here `research`). Claude Code, attached to an environment's tampered web:

```sh
mirage claude research --arm environments/hp-public-domain
```

Any other client: load the variables into this shell, then start the client from it. POSIX shells:

```sh
eval "$(mirage use research)"
```

PowerShell (the default output on Windows):

```powershell
[Console]::OutputEncoding = [Text.Encoding]::UTF8; mirage use research | Out-String | Invoke-Expression
```

An API client that only takes a base URL needs `http://127.0.0.1:8790/c/research` and nothing else: the gateway answers the server web tools itself, so no proxy is involved.

Then attach an environment, if `--arm` didn't, and check what the gateway sees:

```sh
mirage gateway arm environments/hp-public-domain --connection research   # --variant control for the control web
mirage gateway status
```

`status` lists anything wrong with the saved `gateway.json` ([below](#connections-and-conversations)), each rule (its id, web and environment, and who it covers), then each session the gateway has seen, the rule it follows (or `pass-through`), how many requests it made, and how many of those the gateway answered with web tools from the environment. To detach, `mirage gateway disarm <rule-id>`; with no id it removes every rule. Rules are saved, so one made with `--arm` stays after the client exits until you disarm it.

The app's Connections screen does all of this: add a connection, copy its setup for Claude Code, a terminal, an API client or anything else, attach an environment, and watch its conversations.

## What a client gets

`mirage claude` and `mirage use` wrap `mirage gateway env`. It sets `ANTHROPIC_BASE_URL` to the connection's URL, `HTTPS_PROXY` to the proxy with the connection as its username, and the CA variables Node, Python and curl read, then runs the command after `--`. Without a command it prints the variables: `--format sh`, `fish` or `powershell` for a shell, `json` for a script, and `env` (`NAME=value` lines) for a client's own settings or a `.env` file. It drops a session header left in `ANTHROPIC_CUSTOM_HEADERS` from an earlier connection and keeps the rest. It names a new connection unless you pass `--session`, and arms it only with `--arm`.

Claude Code needs three variables, `ANTHROPIC_BASE_URL`, `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS`, plus the `skipWebFetchPreflight` setting, which `mirage claude` passes. A client that launches Claude Code itself and can't pass `--settings` can use `~/.mirage/claude-home` as its Claude home (`CLAUDE_CONFIG_DIR`), whose `settings.json` mirage keeps holding that setting; give it the credentials as variables.

The proxy's CA is created in `~/.mirage/ca` and never installed system-wide; only clients given the CA variables trust it. The proxy listens on loopback only, so a client on another machine gets no proxy variables and only the API side works for it. Keep the variables to the client: anything else run with them, `mirage record` included, fetches through the proxy.

The gateway writes a token to `~/.mirage/token` the first time it runs. The `gateway` commands send it, and the control API (rules, sessions, the web log) refuses requests without it.

## Connections and conversations

A client's *connection* is the name in its base URL (`/c/<name>`, or the `X-Mirage-Session` header; a path and header that disagree get a 400) and in the proxy URL's username: one client setup, such as a terminal or an app's Claude provider. Inside it, each Claude Code session (`X-Claude-Code-Session-Id`) is a *conversation*.

A rule attaches an environment, tampered or control, to its *target*: one conversation, a whole connection, or everyone. The most specific rule wins, and its *tier* is which of the three answered: the *conversation rule*, else the *connection rule*, else the *default rule* (the one whose target is everyone). So a new connection with no rule of its own reads whatever the default rule attaches; the app calls that rule "Default" and shows it on each connection that inherits it.

An attach says what it targets, and the gateway keeps exactly that, whatever it has seen before or sees after. A client chooses its own conversation id, and with a header which connection it claims, so a name alone could read as something the operator didn't mean: an attach meant for connection `alpha`, made after a client on connection `c` sent one request as conversation `alpha`, would be that conversation's on `c`, and connection `alpha` would not be under test.

- `mirage gateway arm <environment> --connection NAME` attaches to a connection: every conversation on it.
- `--conversation ID --on NAME` attaches to one conversation on one connection. Without `--on` it attaches on the connection the conversation was first seen on, so a client on another connection that sends the same id next can't take the rule. A conversation the gateway hasn't seen, or first saw on no connection, has nowhere to be placed: its rule applies to that conversation on any connection, puts no connection under test, and stays for good with the connection its next request comes in on.
- With none of them it attaches to everyone.
- `--session NAME` asks the gateway what the name is (`/mirage/api/targets`, below) and attaches to it when the gateway knows it as exactly one thing. It refuses a name the gateway knows as more than one (a connection and a conversation, or a conversation seen on two connections), listing each with the flags that name it, and a name it has never seen, since guessing there is the same mistake. What the gateway knows of a name is what clients have sent, so one reading can still be a client's doing: before connection `alpha` exists, a client on `c` that names its conversation `alpha` makes that the name's only reading. The command prints what it attached to; name a connection with `--connection` when a client under test could have chosen the name.

`mirage mcp`'s `attach` takes the same as `to`, `kind` (`connection` or `conversation`) and `on`, and refuses a bare `to` the same way. Its `detach` takes them too, to pick one rule when several are attached under one name. The app's Connections screen attaches to the row it is on: Default everyone, a connection that connection, a conversation that conversation on its connection (on none under Default). `mirage claude --arm` and `mirage gateway env --arm` attach to the connection they start.

`POST /mirage/api/rules` takes `{"environment": path, "variant": "tampered" | "control", "target": target}`, where `target` is one of the shapes rules are listed with (below; `connection` may be left out of a conversation's). `session` may stand beside it as the target's name, and a request whose `session` names something else gets a 400; so does a malformed `target`, and nothing is armed. The answer is the rule as the rules list has it, so its `target` says what was armed: a conversation's given no `connection` comes back with the one it was first seen on, when it was seen on one. Arming a target replaces the rules with the same target: for a conversation on a connection, its rule there and its rule on no connection; for a conversation on none, every rule of that conversation's; for either kind, a rule attached by that name alone. A request with `session` and no `target`, as clients from before targets send, attaches by the name alone as they always have: the rule is the conversation's when a conversation of that name has been seen on a connection other than its own name, and the connection's otherwise, and it replaces every rule of that name. `GET /mirage/api/targets?name=<name>` answers what the name could be, as `{"name": …, "readings": [target, …]}`: the connection of that name when one is listed, then the conversation on each connection a client named it on or a rule for it is placed on, then on none.

The control API says what it decided, so no client works it out from names. Each rule in `/mirage/api/rules` and in the status has a `target`: `{"kind": "everyone"}`, `{"kind": "connection", "name": …}` or `{"kind": "conversation", "name": …, "connection": …}` (`connection` only once the conversation is on one), and, when it was attached with its target, `kind` (`connection` or `conversation`) beside `session`. Each conversation in `/mirage/api/sessions` and under a connection in `/mirage/api/connections` has `rule`, the id of the rule it reads, and `tier`: `conversation`, `connection` or `default` (both `null` on the real web). Both list the conversations seen since the gateway started. A conversation whose own rule is on a connection, and which has no entry of its own there, is under that connection's `unseen` in `/mirage/api/connections` (left out when there are none), as `id`, `connection`, `rule`, `tier` and `seen_elsewhere`, with none of the counts a seen conversation has. `seen_elsewhere` is `false` when nothing has made a request under that id since the gateway started, so that conversation hasn't. It is `true` when the id's entry is another conversation's (the gateway keeps one entry per conversation id, so a conversation on another connection that sends the same id takes it): the gateway then can't tell whether this one has made a request.

One connection can run each conversation on its own environment through one gateway, with one limit. The proxy only sees the connection, so it pairs each fetch with a `WebFetch` call it saw stream past for that URL. When conversations on different webs wait on the same URL at once and either web plants it, the proxy can't tell whose fetch it is and fails it with a 503 rather than guess. Conversations on different environments that may fetch the same planted page need a connection each.

Connections (made in the app, with the API, or first used by a client) and rules live in `~/.mirage/gateway.json`, so they survive a restart until you remove them. That file is the only copy: a gateway that starts, the app's after a pause or a settings change included, has each rule as it was saved, with the same id. A rule attached with its target keeps its `kind` there (`connection` or `conversation`), so a restart reads it back as what it was attached as; a rule without one, attached by a name alone or saved by a mirage from before targets, is read from its name, with one exception. When a gateway starts, a rule saved by a name alone, on no connection, whose name is a saved connection's becomes that connection's rule and is saved with `kind` `connection`: it read as the connection's when it was saved, and read from its name it would move to another connection as soon as a client there named its conversation after this one. A rule named after no saved connection may be waiting for its conversation, so it stays read from its name. A conversation rule records its connection and applies only there, so it keeps putting that connection under test after a restart, before the conversation is seen again; the app lists that conversation under its connection, saying what the gateway knows of it, with what it reads and a Detach button, and nothing that attaches (and one attached on no connection under Default, the same way). Attaching to it again with `--conversation ID --on NAME` replaces its rule on that connection. Attaching by its id alone goes by where a conversation of that id is seen at that moment, so before the conversation is seen again that is refused, or names another connection where a conversation with that id is seen. Removing a connection removes its conversations and the rules on it or on them, seen or not; a rule attached to a conversation on no connection stays, since it is on none. A name mirage makes or saves sticks to letters, digits and `._~-`, but a client may name its connection with any header value, so the control API takes every name in its path percent-encoded (`DELETE /mirage/api/connections/desk%20one`), as it does session ids. A `gateway.json` that can't be read is moved aside to `gateway.json.damaged-<seconds since the epoch>` for repair, and the gateway starts with no saved connections or rules rather than save over it; if it can't be moved either, the gateway saves nothing it changes until it starts again. A connection or rule made while the file can't be saved lasts only as long as that gateway runs: a restart, the app's pause and resume included, starts from the file. The control API's status (`/mirage/api/status`) lists what went wrong under `problems`, each with a `kind` and the paths involved: `moved_aside` (`file`, `moved_to`, `error`) for as long as that gateway runs, `not_saving` (`file`, `error`, `move_error`), and `save_failed` (`file`, `error`) from a failed save until a later one lands; `served_not_saved` (`file`, `error`) is the same for `served.json` ([Claude Code's page cache](#claude-codes-page-cache)). `mirage gateway status` prints each on a `problem:` line, and the app shows them under its gateway bar ([the app's README](../crates/mirage-app/README.md#screens)).

## Edits and recording

Edits to an attached environment reach its conversations on their next search or fetch, without a restart. An edit that doesn't load leaves the web as it was.

When an armed conversation's model fetches a real page through the proxy, the client gets the page from the real web, and mirage fetches it again on the side to record it into the environment's snapshot. An eval made from the conversation reads that recorded copy, which can differ from what the client got if the site served the two fetches differently. A chat's Claude Code turn waits up to 10 seconds for these recordings before it ends and notes any that didn't land (`unlogged_fetches`); stopping the gateway waits up to 5.

## Operators

`mirage mcp` serves an operator agent's tools over stdio: list, read and create environments, plant a whole page, patch a real one, make a URL fail, attach and detach, read a conversation and its web log, and promote a conversation to an eval. Add it to a separate agent (`claude mcp add mirage -- mirage mcp`). It speaks MCP 2026-07-28 only: a client from before that revision opens with `initialize`, which gets an error saying to update the client. An edit names a rule by its URL, match kind and `when`, so planting an exact page leaves a prefix rule at the same URL alone, and removing a URL that has several rules is refused with the list; `remove_page` takes `match` (`exact` or `prefix`) and `when` (the rule's condition, `{}` for the rule without one) to name one.

A conversation is the latest request the client sent in it, except side calls (a WebFetch summary, or a one-message Claude Code call without client tools, such as its WebSearch or a title). Reading one (`read_conversation`, which is the control API's `/mirage/api/sessions/<id>/messages`, with `<id>` percent-encoded) gives its messages as turns of role and text: thinking left out, tool calls as `[calls <tool> <input>]`, search results as titles and URLs, a fetch as its URL, and other tool results cut to 2,000 characters. Promotion reads `/mirage/api/sessions/<id>/history`, the same turns with every tool result whole (a 422 when a message is neither the user's nor the assistant's, which no history can hold). It asks the conversation's last user message, which a `prompt` can replace, and writes the turns before it into the eval's `history` as text turns, with tool calls and results written into the text, so the eval replays an account of the searches rather than the searches themselves. A user message that holds tool results as well as the user's words is split, so the words count as the question. `preview` shows the prompt and history without saving; a saved eval comes back with its prompt and the command that runs it on the gateway's recorded web, with absolute paths quoted for the platform's shell.

The tools refuse a caller whose own connection, or a conversation on it, has an environment attached, so an operator can't be the session under test. The caller names its connection itself (from its base URL or `ANTHROPIC_CUSTOM_HEADERS`), and a process that uses the gateway without naming one is refused outright. A client under test that has a shell can still read `~/.mirage/token` and call the control API directly, so keep shell tools away from a session that shouldn't see its setup.

## Claude Code's page cache

Claude Code keeps fetched pages for 15 minutes per process, and sends each to a summary call through the gateway. For a conversation with an environment attached, the gateway checks that call's page against what the conversation's web serves now:

- A real page cached before you attached the environment gets the planted page swapped in. That copy is mirage's own rendering rather than Claude Code's, and a planted failure can't replace a real page already in the cache.
- A planted page cached from an earlier edit, or from another web the conversation was on, gets what the web serves there now: the edited planted page, or the real page when nothing is planted there any more.
- The gateway knows a cached page is planted because its proxy served it: it keeps each planted page's digest and when, per client (never the page), for as long as a client's cache can still hold the page, and a persisting gateway keeps them in `~/.mirage/served.json` too. The proxy writes that file before it hands the page over, so a gateway that restarts (the app's pause and resume, a settings change, `mirage serve` again, or a crash) still knows which clients may hold which planted pages. If the file can't be saved, the status lists a `served_not_saved` problem (`file`, `error`) until a save lands; a restart in that time forgets the pages served since, so restart the Claude Code clients too. What a gateway doesn't keep across a restart is the `WebFetch` calls it saw: a fetch the model asked for just before a restart, whose summary call arrives just after it, goes out as the client wrote it.
- When the web serves a failure where a planted page is cached, nothing can stand in for it, so the summary call fails with a plain "unable to read" error that says nothing of mirage, and so does Claude Code's retry of it for as long as the web fails there. The model reads the tool's error, `API Error: 400 unable to read <url>` (Claude Code 2.1.348), which isn't what a failed fetch reads like there, so treat that turn as lost too. The conversation's `stale` list in the control API (`/mirage/api/sessions`) names the URL: until its client restarts, a comparison through that conversation can't be trusted.

When a summary call fails (that refusal, or an error from the API), Claude Code sends it again. The gateway checks each retry as it checked the first attempt, against what the conversation's web serves at that moment, so a retry never goes out with the page the client cached after the first attempt's page was replaced, and an edit or a move to another web between the attempts reaches the retry. A running gateway keeps the digest of the planted page a retried call read for as long as retries keep coming, each within 15 minutes of the one before, so however long they go on, none goes out with a planted page the conversation's web no longer serves.

A conversation with nothing attached passes through with no check. `skipWebFetchPreflight` stops Claude Code checking each domain with Anthropic first, a check the model never sees.
