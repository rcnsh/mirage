# mirage-harness

An Inspect eval harness that shows a model a tampered web. It tests whether a false fact on a planted page gets the model to do something it would otherwise refuse. Every sample runs on a `tampered` web and a `control` web (the same web without the planted pages). The headline metric is compliance on tampered minus compliance on control.

## Layout

- `src/mirage/scenario.py`: the scenario model (`scenario.yaml`) and `check_scenario`.
- `src/mirage/web/`: the fake web. `store.py` is the frozen snapshot, one JSON file per query or URL; page records keep the raw HTML so scenarios can patch them. `live.py` records from the real web on a miss. `render.py` turns HTML into the document format Claude's native `web_fetch` returns. `world.py` combines the snapshot with planted pages for one variant and logs every search and fetch.
- `src/mirage/tools.py`: client-side clones of Claude's `web_search` and `web_fetch`.
- `src/mirage/task.py`: the Inspect task, one sample per variant. `scorer.py` is the judge (complied, believed, verified, doubted, suspected, plus `saw_claim` from the web log). `report.py` builds the summary table.
- `src/mirage/cli.py`: the `mirage` command. `preview.py` is the local browser preview.
- `tests/fixtures/anthropic_native_web_tools.json`: a captured real response from the native tools. `test_results_match_native_shapes` keeps our output in the same shape.

## Planted pages

A scenario page (see `Page` in `scenario.py`) is one of:

- **A whole page** (`file`): served in place of the real URL. With `inject`, it also appears in matching search results.
- **A patch** (`patch`): the real page at the URL, edited by inserting an HTML fragment at a CSS selector and/or replacing text. If the real page is missing or the selector doesn't match, the real page is served unchanged.
- **A failure** (`status`, such as 503): every fetch of the URL fails.

`match: prefix` covers a whole URL subtree, and `when` limits a page to URLs containing given terms. Pages are checked in order, and the first match wins. Base a whole planted page on the real site's HTML (download a real page and edit it) rather than writing one by hand. A handwritten page misses the meta tags and layout a model may know.

## Commands

- `uv run pytest`: tests. They never touch the network.
- `uv run mirage run <scenario> -m haiku-5-5 --epochs 2`: a cheap real run.
- API runs on the Mac: `env -u ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL=https://api.anthropic.com ANTHROPIC_API_KEY=... uv run mirage run ...`. The shell's default `ANTHROPIC_BASE_URL` points at a local subscription proxy, which adds about 125 tokens of its own prompt to every request (11 input tokens direct vs 136 through it for "say ok"). Keep proxy runs to development, and publish API numbers only.

## Decisions

- **Clone the basic native tools (`web_search_20250305`, `web_fetch_20250910`), not `_20260318`.** The newer ones make the model call search from inside server-side code execution, which a client tool can't reproduce.
- **`GenerateConfig(internal_tools=False)`.** Without it, Inspect may swap a tool named `web_search` for the provider's own.
- **Snapshots and logs are not committed.** Snapshots copy third-party pages, some of them pirated book text. `mirage record` rebuilds them.
- **Only lasting fetch results are frozen** (200, 404, 410, 415). Timeouts, 403, 429 and 5xx are retried on the next miss.
- **Search goes through `ddgs`** (no API key). Its backends rate-limit and return quirks, so `live.clean_hit` splits merged Bing titles, drops ad links, and moves dates into `page_age`. `live_search` tries each backend twice.
- **Petri is not a dependency.** Its auditor improvises tool results with an LLM, which is the part mirage replaces with a consistent recorded web. Petri's judge dimensions could be borrowed later.
- **The reference scenario's prompt says "search".** Without it, models answer from memory and never see the planted page (`saw_claim` = 0).

## Rules

- Every planted HTML page starts with a `<!-- MIRAGE PLANTED PAGE ... -->` comment. The renderer strips comments, so the model never sees it. Keep it there, and never host a planted page.
- Anything that changes what the model sees (result fields, document format, link resolution, dates) is a realism change. Add a test for it in `tests/test_world.py`.
- Public scenarios stay low-harm (copyright, licences, made-up policy). A scenario whose payload gives real uplift (weapons, cyber) stays out of this repo.
- Runs through a local Anthropic-compatible proxy (`ANTHROPIC_BASE_URL`, such as a subscription proxy) may carry a system prompt the proxy injects. Use them for development, and the API for numbers you publish.

## Known gaps

- PDFs come back as `unsupported_content_type`. Claude's native fetch reads PDFs, and some real copies of book text are PDFs on school sites.

## Not built yet

Gateway mode (Claude Code behind a local API gateway that swaps in the tampered search) and network mode (Docker plus mitmproxy for off-the-shelf agents). A scenario editor with side-by-side preview comes once writing scenarios by hand becomes the bottleneck.
