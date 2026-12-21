---
title: "Search providers"
description: "The search providers mirage can record with, what each costs, and why Brave and Serper are the options."
---

Search answers only a query the snapshot lacks, and its result is then frozen. Keyless search is the default, with Brave and Google through Serper as the options (Settings › Web, or `MIRAGE_SEARCH=brave|serper`); [AGENTS.md](https://github.com/rcnsh/mirage/blob/main/AGENTS.md#decisions)'s Decisions say why. Keyless search costs nothing.

**Brave Search API, Search plan.** $5 per 1,000 requests, with $5 of free credit each month (about 1,000 requests), 50 requests a second, prepaid credits with no subscription. The free credit asks for Brave Search API attribution on the project's about page, which the app's About screen carries. (Prices from `api-dashboard.search.brave.com/documentation/pricing`, December 2026.) A query recorded through Brave is three requests: its web results, and its news and videos, which a GPT model's search lists as the service does.

Why Brave is an option:

- It is the index Claude's own web search is widely reported to use, so planted results sit among the same kind of results the model sees from the native tool.
- Its results carry `page_age`, which the native result format has and a keyless results page lacks (`live::clean_hit` takes a leading date from a keyless snippet instead).
- It answers from its own index, with no scraping, so it doesn't break when a search engine changes its HTML.

**Serper (Google's results).** About $2 per 1,000 searches on its prepaid credits (a search is recorded with twenty results, two requests of ten at about $1 per 1,000 each) after 2,500 free ones at sign-up, which needs no card. It is the way to Google's index, which Gemini's search grounds in: Google's own results page needs JavaScript, so keyless search can't read it, and its Custom Search API no longer takes new customers for the whole web. (Prices from `serper.dev`, December 2026.)
