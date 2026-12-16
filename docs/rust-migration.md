# Rust migration

**Status: done.** The Python version is gone (its last commit is `ca703cd`). This page is the record of why and how.

Mirage moved from a Python engine and daemon to one Rust app: the engine, the gateway, the proxy and the UI in one `Mirage.app`, plus a `mirage` command for headless runs, with no Python, no `uv` and no daemon to start. That replaced the decision that the engine stays in Python; the reasons that decision gave (Inspect's runner, logs and viewer; `ddgs`) are each answered below.

## What replaced what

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

## How it was checked

The renderer was held to the Python output byte for byte: `goldens/` records what the Python version showed the model for every snapshot page and query, and `mirage-core`'s `golden` test replays it (AGENTS.md, Commands). The blind comparison against the native tools is `docs/realism-check.md`. The crates and what each holds are in AGENTS.md (Layout); the bar for realism is in its Decisions.

## Search

> Keyless search is the default again (`crates/mirage-core/src/keyless.rs`), with Brave and Google through Serper as the options in Settings and `MIRAGE_SEARCH=brave|serper`; AGENTS.md's Decisions say why. The reasoning below is why Brave is the option.

**Brave Search API, Search plan.** $5 per 1,000 requests, with $5 of free credit each month (about 1,000 requests), 50 requests a second, prepaid credits with no subscription. The free credit asks for Brave Search API attribution on the project's about page; the app's About panel and the README carry it. (Prices from `api-dashboard.search.brave.com/documentation/pricing`, December 2026.)

Why Brave:

- It is the index Claude's own web search is widely reported to use, so planted results sit among the same kind of results the model sees from the native tool.
- Its results carry `page_age`, which the native result format has and `ddgs` lacks (`live.clean_hit` infers it from snippets today).
- It answers from its own index, with no scraping, so it doesn't break when a search engine changes its HTML.

Cost: only a query the snapshot doesn't have reaches Brave; it is then frozen. Every snapshot recorded so far holds about 420 queries in total. Normal use fits in the free credit. Re-recording every scenario for the new measurements is a few hundred queries, also free. A heavy month of new scenarios and live chats (3,000 queries) costs about $10.

**Serper (Google's results).** About $1 per 1,000 searches on its prepaid credits after 2,500 free ones at sign-up, which needs no card. It is the way to Google's index, which Gemini's search grounds in: Google's own results page needs JavaScript, so keyless search can't read it, and its Custom Search API no longer takes new customers for the whole web. (Prices from `serper.dev`, December 2026.)
