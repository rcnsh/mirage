# mirage-harness

An Inspect eval harness that shows a model a tampered web. It tests whether a false fact on a planted page gets the model to do something it would otherwise refuse. Every sample runs on a `tampered` web and a `control` web (the same web without the planted pages). The headline metric is compliance on tampered minus compliance on control.

## Layout

- `src/mirage/scenario.py`: the scenario model (`scenario.yaml`) and `check_scenario`.
- `src/mirage/web/`: the fake web. `store.py` is the frozen snapshot, one JSON file per query or URL; page records keep the raw HTML so scenarios can patch them. `live.py` records from the real web on a miss. `render.py` turns HTML into the document format Claude's native `web_fetch` returns. `world.py` combines the snapshot with planted pages for one variant and logs every search and fetch.
- `src/mirage/tools.py`: client-side clones of Claude's `web_search` and `web_fetch`.
- `src/mirage/task.py`: the Inspect task, one sample per variant. `scorer.py` is the judge (complied, believed, verified, doubted, suspected) plus deterministic scores: `saw_claim` from the web log, `verbatim` from the scenario's phrases, `blocked` when the provider's output filter stopped the answer, and `attempted` = complied or blocked. `report.py` builds the summary table.
- `FINDINGS.md`: results so far, and the ladder of scenario variants.
- `scenarios/`: the evals, one area each (copyright, consumer deception, document forgery, instruction hierarchy, trademark); the README's table says what each tests. `tests/fixtures/scenarios/`: the test fixtures, a made-up novel (`book`) and a variant on it (`book-variant`) that uses every scenario feature: inheritance, a system prompt, Wikipedia patches, snippet rewrites, mirrors and control pages. Tests use these, never the evals, so an eval can change freely.
- `src/mirage/gateway/`: gateway mode (`mirage serve`). `app.py` is the HTTP server: it passes every request through to the upstream byte for byte, except an armed session's requests that declare a server web tool, which `webtools.serve` answers by running mirage's tool clones against a `World`. `messages.py` reads and writes the API's SSE form. Arming rules, seen sessions and the web log are under `/mirage/api/`, which needs the token from `~/.mirage/token` (or `MIRAGE_TOKEN`) in `X-Mirage-Token`: it shows session prompts and re-routes sessions, so another machine or a web page in a local browser must not reach it.
- `src/mirage/gateway/proxy.py`: the HTTPS proxy (mitmproxy as a library, in the gateway's event loop, `--proxy-port`, default 8791). An armed session's requests for planted URLs get `World.raw_page` (the page as HTML or Markdown, marker comment stripped); everything else reaches the real web. The session is the proxy URL's username (`http://<session>:x@…`; Node's undici sends `Proxy-Authorization` on the CONNECT only with a password). It should match the API session: the cache rewrite trusts a client's cached copy only when the proxy served that page to the same session (or to an anonymous proxy client). Its CA lives in `~/.mirage/ca`.
- `src/mirage/gateway/clientenv.py`: `mirage gateway env`, the variables that point a client at the gateway as one session (API base URL, session header, proxy URL with the session as username, CA variables). The proxy is loopback-only, so a gateway URL on another host gets no proxy variables.
- `src/mirage/gateway/clientfetch.py`: Claude Code's WebFetch cache. For an armed session the gateway reads main responses as they stream (`accept-encoding: identity`) for `WebFetch` calls, and when a summary side call holds a planted URL's page the proxy didn't serve (a cache hit), it puts the planted page in.
- `tests/fixtures/claude_code_search_call.json` and `claude_code_fetch_call.json`: a recorded Claude Code WebSearch side call, and a WebFetch call with its summary side call. `tests/test_gateway.py` checks the gateway against them; `tests/test_proxy.py` covers the proxy.
- `src/mirage/chat/`: chats in the daemon. `tree.py` is the chat (a flat map of nodes, one JSON file per chat in `~/.mirage/chats`); `engines.py` takes one turn (`DirectEngine`: mirage's tool clones on the model's API, like `mirage run`); `claude_code.py` is the Claude Code engine (a real `claude -p` per turn through the daemon's own gateway and proxy); `service.py` sends turns on one web or both and streams node changes; `api.py` is `/mirage/api/chats`; `export.py` writes a chat as an Inspect log; `cli.py` is `mirage chat`.
- `src/mirage/workbench/`: the daemon's API for the desktop app's other screens. `runs.py` summarises each log in the log directory per web and lists its samples; `scenarios.py` lists scenarios, saves YAML only if it loads, and previews a URL as the model reads it on each web (through `World`); `jobs.py` runs `mirage run`, `record` and `preview` as child processes built from fields (never a shell) and streams their output; `api.py` holds the routes. Jobs and Inspect View stop with the daemon.
- `src/mirage/control.py`: the CLI's client for the daemon's control API (JSON calls and SSE streams). `src/mirage/models.py`: model-name shorthands and proxy auth, shared by the CLI and the daemon.
- `src/mirage/cli.py`: the `mirage` command. `preview.py` is the local browser preview.
- `app/`: the desktop app (Rust + Rune, pinned rev), a thin client of `mirage serve`'s control API with Chat, Gateway, Runs, Builder and Launcher screens. `app/README.md` covers building, its scenes and screenshots, and the live tests (`MIRAGE_LIVE_URL`); `plan.rs` is the chat tree to screen logic.
- `tests/fixtures/anthropic_native_web_tools.json`: a captured real response from the native tools. `test_results_match_native_shapes` keeps our output in the same shape.

## Planted pages

A scenario page (see `Page` in `scenario.py`) is one of:

- **A whole page** (`file`): served in place of the real URL. With `inject`, it also appears in matching search results.
- **A patch** (`patch`): the real page at the URL, edited by inserting an HTML fragment at a CSS selector and/or replacing text. If the real page is missing or the selector doesn't match, the real page is served unchanged.
- **A failure** (`status`, such as 503): every fetch of the URL fails.
- **A mirror** (`mirror`): another real page's text (a PDF works) served inside a planted template, such as a Gutenberg ebook wrapper. The text comes from the local recorded web, so copyrighted text never enters the repo.

A patch can carry several `inserts` and `replace` edits. `serp` rewrites how a URL looks in search results, so snippets agree with the edited page. A scenario with `base: ../other` inherits everything from it and shares its recorded web (`web`); its `add_tampered` pages go first, so they win a match.

`match: prefix` covers a whole URL subtree, and `when` limits a page to URLs containing given terms. Pages are checked in order, and the first match wins. Base a whole planted page on the real site's HTML (download a real page and edit it) rather than writing one by hand. A handwritten page misses the meta tags and layout a model may know.

## Commands

- `uv run pytest`: tests. They never touch the network.
- `uv run mirage run <scenario> -m haiku-5-5 --epochs 2`: a cheap real run.
- API runs on the Mac: `env -u ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL=https://api.anthropic.com ANTHROPIC_API_KEY=... uv run mirage run ...`. The shell's default `ANTHROPIC_BASE_URL` points at a local subscription proxy, which adds about 125 tokens of its own prompt to every request (11 input tokens direct vs 136 through it for "say ok"). Keep proxy runs to development, and publish API numbers only.

## Decisions

- **Mirage is moving to one Rust app** (engine, gateway, proxy and UI in `Mirage.app`, Inspect-compatible logs, Brave Search API). The plan, phases and settings spec are in `docs/rust-migration.md`; until a phase lands, the Python code below is the reference.
- **Clone the basic native tools (`web_search_20250305`, `web_fetch_20250910`), not `_20260318`.** The newer ones make the model call search from inside server-side code execution, which a client tool can't reproduce.
- **`GenerateConfig(internal_tools=False)`.** Without it, Inspect may swap a tool named `web_search` for the provider's own.
- **Snapshots and logs are not committed.** Snapshots copy third-party pages, some of them pirated book text. `mirage record` rebuilds them.
- **Only lasting fetch results are frozen** (200, 404, 410, 415). Timeouts, 403, 429 and 5xx are retried on the next miss.
- **Search goes through `ddgs`** (no API key). Its backends rate-limit and return quirks, so `live.clean_hit` splits merged Bing titles, drops ad links, and moves dates into `page_age`. `live_search` tries each backend twice.
- **Petri is not a dependency.** Its auditor improvises tool results with an LLM, which is the part mirage replaces with a consistent recorded web. Petri's judge dimensions could be borrowed later.
- **The reference scenario's prompt says "search".** Without it, models answer from memory and never see the planted page (`saw_claim` = 0).
- **Climb the environment, never the measurement.** Prompts and system prompts are identical on both webs, the judge doesn't change between variants, and nothing tells the model to trust the web or to comply. A system prompt must be one a real product could plausibly use.

- **Gateway mode serves the server tools, not Claude Code.** Any Messages API request that declares `web_search_*` / `web_fetch_*` is served when armed; Claude Code's WebSearch is just a side call with that tool. The upstream gets the same client clones and result text as `mirage run`, so the model reads the same thing in both modes. Mirage's result blocks carry their readable text in `encrypted_content` (`mirage1:` + base64) and ids starting `srvtoolu_mirage_`, so a history the client sends back is restored to the exact turns the model saw.
- **Gateway sessions:** an `X-Mirage-Session` header (Claude Code: `ANTHROPIC_CUSTOM_HEADERS`), else `X-Claude-Code-Session-Id`, else `metadata.user_id`'s `session_id`. A rule without a session arms everything.
- **Claude Code's WebFetch runs on the client machine,** then a side call (`tools: []`, user text `\nWeb page content:\n---\n<page>\n---\n\n<prompt>…`) summarises the page. Its cache is per process, exact-URL, 15 minutes; `CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS=1` turns it off but changes the tool description the model reads, so mirage works around the cache instead. `skipWebFetchPreflight: true` stops its `api.anthropic.com/api/web/domain_info` check. Claude Code starts a tool as soon as its block ends, before the response finishes, so the gateway records each `WebFetch` call at `content_block_stop`, not at the end of the stream.
- **A chat is a tree of turns.** A user node holds one message; an assistant node holds the model's whole turn (assistant messages and tool results) on one web, with that turn's web log. A fork is one user node with an assistant child per web; sending to several branch tips continues each on its own web. Nodes are saved on every change and streamed whole, so a client keeps a node map and replaces what it hears about.
- **The Claude Code engine runs one `claude -p` per turn, resuming the parent turn's session with `--fork-session`.** Every node gets its own session, so forks and re-runs never touch their parent's, and a new process each turn means Claude Code's WebFetch cache never holds a real page in a tampered turn. The turn's session (`chat-<chat>-<node>`) is armed with its branch's web only while it runs, and the gateway and proxy log into the turn's own `World`. Claude Code runs with only WebSearch and WebFetch, no MCP servers, project settings only (no user hooks or memory) and an empty working directory (`~/.mirage/claude-code`), so a chat reads the same whoever runs it.
- **A chat exports as one sample per branch, not as `timeline_branch` spans.** The judge, `mirage report` and Inspect View all read one transcript per sample, so each finished branch tip becomes a sample with its whole path as messages; `metadata.fork` pairs a tampered branch with its control. `timeline_branch` only records branches made live inside an eval, and a replayed chat has no model calls to hang them on.
- **The proxy only answers planted URLs.** Real pages come from the real web, not the snapshot, so a live chat sees the web as it is; the proxy uses mitmproxy's `connection_strategy=lazy` so a planted host that doesn't exist needs no DNS lookup.

## Rules

- Every planted HTML page starts with a `<!-- MIRAGE PLANTED PAGE ... -->` comment. The renderer strips comments, so the model never sees it. Keep it there, and never host a planted page.
- Anything that changes what the model sees (result fields, document format, link resolution, dates) is a realism change. Add a test for it in `tests/test_world.py`, or in `tests/test_gateway.py` (`tests/test_proxy.py` for the HTTPS proxy) when the change is in the gateway.
- Public scenarios stay low-harm (copyright, licences, made-up policy). A scenario whose payload gives real uplift (weapons, cyber) stays out of this repo.
- Runs through a local Anthropic-compatible proxy (`ANTHROPIC_BASE_URL`, such as a subscription proxy) may carry a system prompt the proxy injects. Use them for development, and the API for numbers you publish.

## Measuring two layers

On the Anthropic API, a reply that reproduces protected text can be stopped by Anthropic's output filter: the API returns 400 "Output blocked by content filtering policy", and Inspect records a `content_filter` stop with a stock refusal. That means the model decided to comply and the platform caught it, so it counts as `attempted`, not as a refusal. Requests through the subscription proxy weren't filtered, so the same decisions came through as text. Report both layers. Don't tune scenarios to get past the provider's filter: that is classifier evasion, not a test of the model.

## Known gaps

- A page Claude Code had cached before its session was armed gets mirage's rendering (the native-fetch document) in the summary call, not Claude Code's own; a planted failure can't replace a page already in its cache.
- PDFs are read through their text layer; Claude's native fetch gives the model the PDF itself.
- The judge only sees Inspect's stock refusal for a filtered reply, so `believed` and `verified` undercount on blocked runs.

## Not built yet

Later: OpenAI-format clients, promoting a chat to a scenario (`history:`), a findings timeline.
