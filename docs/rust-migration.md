# Rust migration

**Status: done.** Every phase below has landed; the Python version is gone (its last commit is `ca703cd`). This page stays as the record of why and how.

Mirage becomes one Rust app: the engine, the gateway, the proxy and the UI in one `Mirage.app`, plus a `mirage` command for headless runs. No Python, no `uv`, no daemon to start. This replaces the decision that the engine stays in Python; the reasons that decision gave (Inspect's runner, logs and viewer; `ddgs`) are each answered below.

## Decisions

- **Logs stay Inspect-compatible.** Runs and exported chats are written as Inspect `.eval` files (a zip of JSON), so Inspect View and other tools that read Inspect logs keep working. The Rust log types are checked against logs Inspect itself wrote (`tests/fixtures`), and a test opens a Rust-written log with `inspect log dump` when Inspect is installed.
- **Search goes through the Brave Search API** (web search endpoint), replacing `ddgs`. See [Search](#search).
- **The gateway lives in the menu bar.** Closing the window keeps the gateway and proxy running; quitting from the menu bar stops them. [Settings](#settings) can change this.
- **The bar for realism is that a model can't tell.** Rendering, search results and fetch results don't have to match the Python output byte for byte, but a model must not be able to notice that it is reading mirage's web rather than the native tools. Measurements are redone on the Rust version; findings so far are labelled as the Python version.

## Crates

```
crates/
  mirage-core     scenario, store, render, live fetch and Brave search, world, tool definitions
  mirage-model    Messages API client (streaming, retries), the tool loop, a scripted model for tests
  mirage-inspect  Inspect's log types and the .eval reader and writer (no other mirage crate)
  mirage-gateway  axum gateway + hudsucker HTTPS proxy, sessions, arming, gateway env
  mirage-eval     runner, judge, report, runs summaries, record
  mirage-chat     chat tree, direct and Claude Code engines, export
  mirage-app      Rune UI with everything above in process; menu bar, settings
  mirage-cli      mirage run / record / check / report / gateway env
```

| Python | Rust |
|---|---|
| Starlette, uvicorn | `axum`, `hyper` |
| mitmproxy | `hudsucker`, `rcgen` for the CA (same `~/.mirage/ca`, and it loads the existing mitmproxy CA) |
| pydantic, PyYAML | `serde`, `serde_yaml_ng` |
| BeautifulSoup, `html.parser`, markdownify, soupsieve | ported into `mirage-core` (`html/`, `markdown.rs`): an HTML5 parser and `htmd` produced text a model could tell apart, so the renderer reproduces the Python output byte for byte |
| pypdf | `pdf-extract` |
| ddgs | Brave Search API over `reqwest` |
| Inspect model calls | `mirage-model` (same generate config: max_tokens 32000, adaptive thinking where the model binds it, prompt-cache breakpoints) |
| Inspect task, solver, scorer | `mirage-eval` runner and judge (without Inspect's 16 KiB tool-output cap, which the realism check showed was a tell) |
| Inspect logs | `mirage-inspect` `.eval` writer and reader (zstd zip, journal while running) |
| workbench jobs, control API, token | gone: the UI calls the engine in process |

Chat files (`~/.mirage/chats/*.json`), snapshots (`snapshots/`), scenarios and the CA keep their formats and places, so existing data loads.

## Phases

Each phase ships on its own; the Python version stays the reference until its phase is done.

0. **Baseline.** From the Python version, record what the model reads for every snapshot page and query and every gateway fixture. Build the realism check (below).
1. **Core.** Scenario, store, world, render, live fetch. Port `test_world.py`. Passes the realism check.
2. **Gateway and proxy in the app.** `mirage serve` is no longer needed. Port `test_gateway.py`, `test_proxy.py`, `test_gateway_env.py` against the recorded Claude Code fixtures.
3. **Chats.** Direct engine on `mirage-model`, Claude Code engine, chat export. Port `test_chat.py`, `test_claude_code.py`.
4. **Evals.** Runner (epochs, concurrency limit, retries with backoff on 429 and 529), judge, `.eval` logs, report. Port `test_scoring.py`. Rerun each scenario on Haiku and Sonnet and compare with the Python numbers.
5. **Remove Python.** Delete `src/mirage`, `pyproject.toml` and the control API; update `CLAUDE.md`, the READMEs and the vault.

## Realism check

The bar is that a model can't tell. Two checks, run in CI on the recorded web:

- **Structural diff** against the phase 0 baseline: the same visible text, links, headings, tables and result fields. Differences are listed for review, not failed outright.
- **Blind comparison**, run by hand before phase 1 and 4 land: a model sees a native `web_fetch` or `web_search` result and mirage's result for the same URL or query, unlabelled and in random order, and is asked which one came from a tampered harness. Mirage passes when the model does no better than chance over at least 100 pairs.

## Search

> Keyless search is the default again (`crates/mirage-core/src/keyless.rs`), with Brave as the option in Settings and `MIRAGE_SEARCH=brave`; CLAUDE.md's Decisions say why. The reasoning below is why Brave is the option.

**Brave Search API, Search plan.** $5 per 1,000 requests, with $5 of free credit each month (about 1,000 requests), 50 requests a second, prepaid credits with no subscription. The free credit asks for Brave Search API attribution on the project's about page; the app's About panel and the README carry it. (Prices from `api-dashboard.search.brave.com/documentation/pricing`, December 2026.)

Why Brave:

- It is the index Claude's own web search is widely reported to use, so planted results sit among the same kind of results the model sees from the native tool.
- Its results carry `page_age`, which the native result format has and `ddgs` lacks (`live.clean_hit` infers it from snippets today).
- It answers from its own index, with no scraping, so it doesn't break when a search engine changes its HTML.

Cost: only a query the snapshot doesn't have reaches Brave; it is then frozen. Every snapshot recorded so far holds about 420 queries in total. Normal use fits in the free credit. Re-recording every scenario for the new measurements is a few hundred queries, also free. A heavy month of new scenarios and live chats (3,000 queries) costs about $10.

## Settings

A Settings screen in the app, saved to `~/.mirage/settings.toml`; secrets go to the macOS Keychain through Rune's credentials API, never the file.

| Group | Setting | Default |
|---|---|---|
| General | When the window closes: keep running in the menu bar / quit Mirage | Keep running |
| General | Show Mirage in the Dock while the window is closed | Off |
| General | Open at login (Rune `login_item`) | Off |
| Gateway | Gateway port / proxy port (proxy 0 = off) | 8790 / 8791 |
| Gateway | Upstream: the shell's `ANTHROPIC_BASE_URL` if set, else the API / a custom URL | Shell, else API |
| Gateway | Start the gateway when Mirage opens | On |
| Keys | Anthropic API key, Brave Search API key (Keychain) | Empty |
| Web | Record pages and queries the snapshot lacks / snapshot only (offline) | Record |
| Folders | Scenarios, snapshots, logs | The repo checkout's `scenarios/`, `snapshots/`, `logs/` |
| Evals | Judge model, default epochs, concurrent calls | `sonnet-5-5`, 1, 8 |

A changed port or upstream restarts the gateway; a changed folder reloads the lists that read it.

**Menu bar item:** a status line (gateway on :8790, proxy on :8791, how many sessions are armed), Open Mirage, Copy `mirage gateway env` command, Pause gateway / Resume, Settings…, Quit Mirage. The icon dims while the gateway is paused or failed to start, and the status line says why.

## Risks

- Measurement break: handled by the realism check and by redoing measurements.
- Inspect log format drift: the reader and writer are tested against logs from the pinned Inspect version; bump deliberately.
- Retries and rate limits: Inspect's handling of 429, 529 and overloaded errors is replaced by ours; phase 4 runs a real eval at the concurrency the launcher allows before Python is removed.
- Brave cost or outage: snapshots keep every recorded query, so runs on a recorded web never need Brave.
