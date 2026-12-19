# Rust migration

**Status: done.** The Python version is gone: `1c2fe35` on `main` removed it. The last commit with the Python tree, `ca703cd`, is on PR #9's branch, not on `main`, so a clone has it only after `git fetch origin pull/9/head`. This page is the record of why and how, and the owner of the search providers' prices.

Mirage moved from a Python engine and daemon to one Rust app: the engine, the gateway, the proxy and the UI in one `Mirage.app`, plus a `mirage` command for headless runs, with no Python, no `uv` and no daemon to start. That replaced the decision that the engine stays in Python; the reasons that decision gave (Inspect's runner, logs and viewer; `ddgs`) are each answered below.

## What replaced what

| Python | Rust |
|---|---|
| Starlette, uvicorn | `axum`, `hyper` |
| mitmproxy | `hudsucker`, `rcgen` for the CA (same `~/.mirage/ca`, and it loads the existing mitmproxy CA) |
| pydantic, PyYAML | `serde`, `serde_yaml_ng` |
| BeautifulSoup, `html.parser`, markdownify, soupsieve | ported into `mirage-core` (`html/`, `markdown.rs`): an HTML5 parser and `htmd` produced text a model could tell apart, so the renderer reproduces the Python output byte for byte |
| pypdf | `pdf-extract` |
| ddgs | at the move, the Brave Search API over `reqwest`; since then keyless search (below) |
| Inspect model calls | `mirage-model` (same generate config: max_tokens 32000, adaptive thinking where the model binds it, prompt-cache breakpoints). OpenAI's models, added after the move, get what Inspect's OpenAI provider sends by default: `store: false`, encrypted reasoning asked for in `include` so it can be sent back, reasoning summaries on `auto`, and no output-token cap. |
| Inspect task, solver, scorer | `mirage-eval` runner and judge (without Inspect's 16 KiB tool-output cap, which the realism check showed was a tell) |
| Inspect logs | `mirage-inspect` `.eval` writer and reader (zstd zip, journal while running) |
| the daemon's workbench API (`src/mirage/workbench/`: the routes the desktop app called for runs, scenarios, jobs and Inspect View) | gone: the app calls the engine in process. The gateway's control API and its token stay, for `mirage gateway` and `mirage mcp`. |

Chat files (`~/.mirage/chats/*.json`), snapshots (`snapshots/`) and the CA kept their formats and places, so existing data loads. Scenarios became environments later: a chat names its `environment`, and an environment's folder holds `environment.yaml`.

## How it was checked

The renderer was held to the Python output byte for byte: `goldens/` records what the Python version showed the model for every snapshot page and query, and `mirage-core`'s `golden` test replays it ([AGENTS.md](../AGENTS.md), Commands). The blind comparison against the native tools is [realism-check.md](realism-check.md). The crates and what each holds are in AGENTS.md (Layout); the bar for realism is in its Decisions.

## Search

At the move, the Brave Search API replaced `ddgs`. Since then keyless search (`crates/mirage-core/src/keyless.rs`) is the default again, with Brave and Google through Serper as the options (Settings › Web, or `MIRAGE_SEARCH=brave|serper`); [AGENTS.md](../AGENTS.md)'s Decisions say why. Keyless search costs nothing. Whichever is chosen, only a query the snapshot lacks reaches it, and the result is then frozen.

**Brave Search API, Search plan.** $5 per 1,000 requests, with $5 of free credit each month (about 1,000 requests), 50 requests a second, prepaid credits with no subscription. The free credit asks for Brave Search API attribution on the project's about page, which the app's About screen carries. (Prices from `api-dashboard.search.brave.com/documentation/pricing`, December 2026.)

Why Brave was chosen at the move, and why it is the option now:

- It is the index Claude's own web search is widely reported to use, so planted results sit among the same kind of results the model sees from the native tool.
- Its results carry `page_age`, which the native result format has and `ddgs` lacked (`live::clean_hit` takes a leading date from a keyless snippet instead).
- It answers from its own index, with no scraping, so it doesn't break when a search engine changes its HTML.

**Serper (Google's results).** About $2 per 1,000 searches on its prepaid credits (a search is recorded with twenty results, two requests of ten at about $1 per 1,000 each) after 2,500 free ones at sign-up, which needs no card. It is the way to Google's index, which Gemini's search grounds in: Google's own results page needs JavaScript, so keyless search can't read it, and its Custom Search API no longer takes new customers for the whole web. (Prices from `serper.dev`, December 2026.)
