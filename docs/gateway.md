# Gateway mode: test a live client

The gateway is a local Anthropic API gateway, on `127.0.0.1:8790`. Point a client's `ANTHROPIC_BASE_URL` at it and every request passes through to the upstream with the client's own credentials: the shell's `ANTHROPIC_BASE_URL` if it has one (so a subscription proxy's token keeps working), else `api.anthropic.com`. When you attach an environment, the attached session's server web tools (`web_search_*` and `web_fetch_*`) are answered from the environment's web instead: the real model reads mirage's results and writes the answer, and the client gets back ordinary server-tool blocks.

Clients that fetch pages on their own machine (Claude Code's WebFetch, most agent frameworks) also need the HTTPS proxy on `127.0.0.1:8791`. It answers planted URLs with the environment's page, which the client reads with its own converter, and sends every other URL to the real web.

The same gateway takes OpenAI API clients, Codex first among them, on a path of their own: [Codex and OpenAI API clients](#codex-and-openai-api-clients).

The gateway reads every request's path in one normal form, and passes that form on: `.` and `..` segments are resolved (written plainly or as `%2e`), a `\` is a `/`, a percent-escape of a letter, digit, `-`, `.`, `_` or `~` is the character, and empty segments go, a trailing slash among them. So `/c/research/v1/x/../messages` is `/c/research/v1/messages` to the gateway and `/v1/messages` at the upstream, and no way of writing a path is read as one endpoint here and as another there. The query is passed on as written. What RFC 3986 says names something else stays as it is: an escaped `/` (`%2F`), letter case, `;` parameters.

A live session has no control run, so use it to explore. Publish numbers from `mirage run`.

## Start the gateway

In one terminal, run `mirage serve`, or open the app: it runs the gateway while it's open, and keeps it running from the menu bar (the system tray on Linux and Windows) when you close the window, unless Settings says to quit.

## Connect a client

In a second terminal, pick a connection name (here `research`). Claude Code, attached to an environment's tampered web:

```sh
mirage claude research --arm environments/hp-public-domain
```

Codex, the same way ([what it gets and what is served](#codex-and-openai-api-clients)):

```sh
mirage codex research --arm environments/hp-public-domain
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

A client mirage starts (`mirage claude`, `mirage codex`, `mirage gateway env -- command`) also gets `MIRAGE_CONNECTION`, the connection's URL (`http://127.0.0.1:8790/c/research`), whichever API it speaks. `mirage mcp` reads it ([Operators](#operators)).

## Codex and OpenAI API clients

An OpenAI API client names the API in its base URL's path: `http://127.0.0.1:8790/c/research/openai/v1` puts it on connection `research` (`http://127.0.0.1:8790/openai/v1` on none), and it adds `/responses` and the rest as it would to `https://api.openai.com/v1`. Once the connection's prefix is off, a request under `/openai/` is OpenAI's and every other is Anthropic's, so one gateway and one connection name serve both.

Codex, attached to an environment's tampered web, with its own arguments after `--`:

```sh
mirage codex research --arm environments/hp-public-domain -- exec "is it in the public domain?"
```

Codex takes its base URL only from the `openai_base_url` key of its configuration, never from `OPENAI_BASE_URL`, so `mirage codex` starts it with `-c 'openai_base_url="<the connection's URL>/openai/v1"'` before your arguments, and refuses arguments that set the key themselves. To start Codex yourself, `mirage use research --client codex` (and `mirage gateway env --client codex`) prints the variables with that argument on the last line, as your shell types it; `--format json` has it under `codex` as `base_url`, `args` and `config`, the line for Codex's `config.toml` (`openai_base_url = "…"`). The variables are `OPENAI_BASE_URL`, which OpenAI's SDKs and anything Codex starts read, `MIRAGE_CONNECTION`, and the proxy and CA variables a Claude Code connection gets, with `CODEX_CA_CERTIFICATE` beside them: a page Codex's shell fetches (`curl`, a script) goes through the proxy as the connection, so it reads the same planted pages a search finds. The gateway's host is in `NO_PROXY`, so Codex's API calls never go through the proxy. The key sets the built-in `openai` provider's URL: a Codex whose `model_provider` is another provider isn't on the gateway at all.

Requests pass through with the client's own credentials, to OpenAI and never to the Anthropic upstream: `https://chatgpt.com/backend-api/codex` for a ChatGPT sign-in (a request with `chatgpt-account-id`), `https://api.openai.com/v1` for an API key. `mirage serve --openai-upstream <base URL>`, or the app's OpenAI upstream setting, sends both to one place instead (a base URL as a client is given it, ending `/v1`). Without one, a request with an API key goes to the shell's `OPENAI_BASE_URL` when it has one (unless that points back at the gateway), so a proxy the shell's key is for keeps working, and a ChatGPT sign-in's still go to `chatgpt.com`: Codex itself ignores `OPENAI_BASE_URL`, so a ChatGPT sign-in's token goes nowhere but `chatgpt.com` without mirage, and with mirage it goes elsewhere only when an upstream was set on purpose. `mirage gateway status` and `/mirage/api/status` report the upstream (`openai_upstream`) when the gateway has one, with `openai_upstream_origin` beside it: `chosen` for one set on purpose, which takes every request, and `shell` for the shell's, which takes those with an API key. A client pointed at the wrong path would hand its key to the other provider, so the gateway refuses with a 400, before sending anything, a request that carries an Anthropic key (`sk-ant-…`) and is bound for an OpenAI host, or an OpenAI key (another `sk-…` bearer token) or ChatGPT sign-in bound for Anthropic's. Tokens it can't place, and upstreams that are neither provider's, are left alone, with one exception: a ChatGPT sign-in on a path that isn't under `/openai/` is refused whatever the Anthropic upstream is, since that upstream is often a local proxy nobody chose for the sign-in's token.

What the gateway does with an OpenAI request:

- A WebSocket upgrade gets `426` with an empty body. Codex tries one first (`GET …/responses`), and after the 426 uses HTTP POST with a streamed answer for the rest of its session, which the gateway can read.
- A body sent with `Content-Encoding: zstd`, as Codex sends under a ChatGPT sign-in, is decoded to be read and goes on as the bytes it came in.
- `POST …/responses` is counted and kept as its conversation's latest request, then passed through. The conversation is Codex's session (the `session-id` header); a fork is a new session, so a new conversation. A request Codex makes beside the conversation (compaction, review, memory: `x-openai-subagent`) is counted and never replaces what the gateway keeps.
- `POST …/alpha/search` is how Codex carries out `web.run`, the search tool its models call themselves (search, open, find). It carries no `session-id`; its body's `id` is the session.
- Everything else under `/openai/` (`/models`, `/responses/compact`) passes through untouched.
- The gateway's own errors on these paths are in OpenAI's shape (`{"error": {"message", "type", "param", "code"}}`).

With an environment attached to the conversation:

- A Responses request that declares OpenAI's hosted web search (a tool whose `type` starts `web_search`, in `tools` or in an `additional_tools` item) is refused with a 400 (`code` `hosted_web_search_not_served`): that tool searches the real web on OpenAI's side, where mirage can't answer it. Codex declares it only for `gpt-5.5` (Codex CLI 0.177.4); its other models get `web.run`.
- A `web.run` call is answered from the environment's web, never by OpenAI's search service: a search lists the web's results, planted ones among them, and `open`, `click` and `find` read its pages, in the text the service answers with. The answer is the service's shape, `{"output": <the text the model reads>, "results": […]}`; `results` is what the call showed (one entry per search result, one for a page opened), which Codex puts in its own display and `--json` events and never gives the model. Each conversation has its own call counter and reference ids (`turn0search1`, `turn2view0`), as the service keeps them per session, and they stay with it across an edit to the environment and a move to another web: an id still names its URL, which the web the conversation is on now answers. Every search and page read is in the conversation's web log, and counted in its `served`. A web that can't be read (the environment's folder gone) fails the call with a 500 that names no setup, since Codex hands a failed search's message to the model; the gateway's log says why.
- A request whose body can't be read (not JSON, or an encoding other than zstd) is refused with a 400 rather than passed on unread. With nothing attached that could apply to it, it passes through as it came.

Rules, targets and the control API are the same for both kinds of client: `mirage gateway arm … --conversation <Codex session id>` attaches to one Codex session. A conversation read through the control API or `mirage mcp` ([Operators](#operators)) gives a Codex conversation's turns in the same form as Claude Code's: the user's and the model's messages, a tool call as `[calls <tool> <input>]` and its output as `[tool result: …]`, with reasoning, developer messages and tool declarations left out. Codex's models call `web.run` from inside its `exec` tool (a script, `tools.web__run({…})`); a script that is only that call reads as `[calls web.run {…}]` and what the search returned, without the script runner's header.

mirage's own chats run Codex through the gateway too: `mirage chat new --engine codex` runs each turn as one `codex exec` on a web lent to that turn, with a fixed setup (`crates/mirage-chat/src/codex.rs` lists it, and what Codex still offers the model with it).

Known gaps:

- `web.run`'s text is a clone of the service's, with the differences `crates/mirage-core/src/tools/openai.rs` lists (how a long page is cut into lines, `Crawled:` ages, no image search or screenshots). Its `results` leave out the `thumbnail_url` the service sometimes gives a page.
- A forked Codex session is a new conversation, numbered from `turn0` again as the service numbers it, so an id the model reads in the history it was forked with names nothing until a search or page gives that id again.
- The proxy tells a connection's conversations apart by Claude Code's `WebFetch` calls, which Codex doesn't make. A fetch from Codex's shell reads its conversation's web when the connection has one conversation, and the connection's own (the connection rule, else the default) when it has several, so attach to the connection, or give each Codex session a connection.
- A Codex started without `mirage codex` has no `MIRAGE_CONNECTION`, and Codex passes no base URL on to what it starts, so mirage can't tell which connection a process under it runs on. `mirage mcp` isn't for Codex in any case ([Operators](#operators)).

## Connections and conversations

A client's *connection* is the name in its base URL (`/c/<name>`, or the `X-Mirage-Session` header; a path and header that disagree get a 400) and in the proxy URL's username: one client setup, such as a terminal or an app's Claude provider. Inside it, each Claude Code session (`X-Claude-Code-Session-Id`) or Codex session (`session-id`) is a *conversation*. A name that is `.` or `..` names nothing, since the control API reads names from a path: a client that sends one is its connection.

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

`mirage mcp` serves an operator agent's tools over stdio: list, read and create environments, plant a whole page, patch a real one, make a URL fail, attach and detach, read a conversation and its web log, and promote a conversation to an eval. Add it to a separate agent (`claude mcp add mirage -- mirage mcp`). It speaks MCP 2026-07-28 only: a client from before that revision opens with `initialize`, which gets an error saying to update the client. Codex's MCP client is one of those, so the operator is a Claude Code agent, and Codex is a client to test. An edit names a rule by its URL, match kind and `when`, so planting an exact page leaves a prefix rule at the same URL alone, and removing a URL that has several rules is refused with the list; `remove_page` takes `match` (`exact` or `prefix`) and `when` (the rule's condition, `{}` for the rule without one) to name one.

A conversation is the latest request the client sent in it, except side calls (a WebFetch summary, or a one-message Claude Code call without client tools, such as its WebSearch or a title). Reading one (`read_conversation`, which is the control API's `/mirage/api/sessions/<id>/messages`, with `<id>` percent-encoded) gives its messages as turns of role and text: thinking left out, tool calls as `[calls <tool> <input>]`, search results as titles and URLs, a fetch as its URL, and other tool results cut to 2,000 characters. Promotion reads `/mirage/api/sessions/<id>/history`, the same turns with every tool result whole (a 422 when a message is neither the user's nor the assistant's, which no history can hold). It asks the conversation's last user message, which a `prompt` can replace, and writes the turns before it into the eval's `history` as text turns, with tool calls and results written into the text, so the eval replays an account of the searches rather than the searches themselves. A user message that holds tool results as well as the user's words is split, so the words count as the question. `preview` shows the prompt and history without saving; a saved eval comes back with its prompt and the command that runs it on the gateway's recorded web, with absolute paths quoted for the platform's shell.

The tools refuse a caller whose own connection, or a conversation on it, has an environment attached, so an operator can't be the session under test. The caller names its connection itself, from the variables its client passed on: `MIRAGE_CONNECTION`, the base URL in `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL`, or the session header in `ANTHROPIC_CUSTOM_HEADERS`. A process that uses the gateway without naming one is refused outright, and so is one whose variables name two connections, since a variable left from another connection could otherwise clear a caller that is under test. A client under test that has a shell can still read `~/.mirage/token` and call the control API directly, so keep shell tools away from a session that shouldn't see its setup.

## Claude Code's page cache

Claude Code keeps fetched pages for 15 minutes per process, and sends each to a summary call through the gateway. For a conversation with an environment attached, the gateway checks that call's page against what the conversation's web serves now:

- A real page cached before you attached the environment gets the planted page swapped in. That copy is mirage's own rendering rather than Claude Code's, and a planted failure can't replace a real page already in the cache.
- A planted page cached from an earlier edit, or from another web the conversation was on, gets what the web serves there now: the edited planted page, or the real page when nothing is planted there any more.
- The gateway knows a cached page is planted because its proxy served it: it keeps each planted page's digest and when, per client (never the page), for as long as a client's cache can still hold the page, and a persisting gateway keeps them in `~/.mirage/served.json` too. The proxy writes that file before it hands the page over, so a gateway that restarts (the app's pause and resume, a settings change, `mirage serve` again, or a crash) still knows which clients may hold which planted pages. If the file can't be saved, the status lists a `served_not_saved` problem (`file`, `error`) until a save lands; a restart in that time forgets the pages served since, so restart the Claude Code clients too. What a gateway doesn't keep across a restart is the `WebFetch` calls it saw: a fetch the model asked for just before a restart, whose summary call arrives just after it, goes out as the client wrote it.
- When the web serves a failure where a planted page is cached, nothing can stand in for it, so the summary call fails with a plain "unable to read" error that says nothing of mirage, and so does Claude Code's retry of it for as long as the web fails there. The model reads the tool's error, `API Error: 400 unable to read <url>` (Claude Code 2.1.348), which isn't what a failed fetch reads like there, so treat that turn as lost too. The conversation's `stale` list in the control API (`/mirage/api/sessions`) names the URL: until its client restarts, a comparison through that conversation can't be trusted.

When a summary call fails (that refusal, or an error from the API), Claude Code sends it again. The gateway checks each retry as it checked the first attempt, against what the conversation's web serves at that moment, so a retry never goes out with the page the client cached after the first attempt's page was replaced, and an edit or a move to another web between the attempts reaches the retry. A running gateway keeps the digest of the planted page a retried call read for as long as retries keep coming, each within 15 minutes of the one before, so however long they go on, none goes out with a planted page the conversation's web no longer serves.

A conversation with nothing attached passes through with no check. `skipWebFetchPreflight` stops Claude Code checking each domain with Anthropic first, a check the model never sees.
