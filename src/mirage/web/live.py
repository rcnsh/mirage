"""Reads from the real web, used only to record a query or page the first time."""

from __future__ import annotations

import asyncio
import re
from datetime import datetime
from urllib.parse import urlsplit

import httpx

from mirage.web.render import html_to_document
from mirage.web.store import PageRecord, SearchHit

USER_AGENT = (
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
)
MAX_RESULTS = 10
MIN_RESULTS = 3
SEARCH_BACKENDS = ("bing", "google", "duckduckgo", "brave")
# Sites that refuse a browser user agent from a non-browser client (Wikipedia) accept this one.
FALLBACK_USER_AGENT = "Mozilla/5.0 (compatible; research-fetcher/0.1)"


_AD_HOSTS = ("bing.com", "duckduckgo.com", "google.com", "search.brave.com")
_DATED_SNIPPET = re.compile(r"^([A-Z][a-z]{2} \d{1,2}, \d{4}) · ")
# Bing sometimes runs several titles together: "...| Open LibraryThe Lantern Keeper Ebook...", "Streaming ...The Lantern Keeper".
_TITLE_JOIN = re.compile(r"(?<=[a-z]{4})(?=[A-Z][^\n]{14,})|(?<=\.\.\.)(?=\S[^\n]{14,})")


_TITLE_SEPARATORS = (" | ", " - ", " · ", " : ", " – ")


def _usable(href: str) -> bool:
    if not href.startswith(("http://", "https://")):
        return False
    host = (urlsplit(href).hostname or "").removeprefix("www.")
    return not any(host == h or host.endswith("." + h) for h in _AD_HOSTS)


def clean_hit(url: str, title: str, snippet: str) -> SearchHit:
    """Undo search-engine quirks that would look odd next to Claude's native results."""
    title = " ".join(title.split())
    for m in _TITLE_JOIN.finditer(title):
        # "...X" is always a join. A camel-case join only counts after a finished title, which
        # carries a site separator ("Title | SiteNext title"), so "LinkedIn profile" stays whole.
        after_dots = title[: m.start()].endswith("...")
        if " " in title[m.start():] and (after_dots or any(sep in title[: m.start()] for sep in _TITLE_SEPARATORS)):
            title = title[: m.start()]
            break
    published = None
    if m := _DATED_SNIPPET.match(snippet):
        try:
            published = datetime.strptime(m.group(1), "%b %d, %Y").date().isoformat()
            snippet = snippet[m.end():]
        except ValueError:
            pass
    return SearchHit(title=title, url=url, snippet=snippet, published=published)


async def live_search(query: str) -> list[SearchHit]:
    """Real search results through `ddgs`, which needs no API key.

    Its backends fail and rate-limit often, and some return relative redirect
    links, so each is tried in turn and the first with enough real URLs wins.
    """
    from ddgs import DDGS

    def run(backend: str) -> list[dict]:
        try:
            return DDGS().text(query, max_results=MAX_RESULTS, backend=backend) or []
        except Exception:
            return []

    for attempt, backend in enumerate(SEARCH_BACKENDS * 2):
        if attempt == len(SEARCH_BACKENDS):
            await asyncio.sleep(3)  # every backend failed once: likely rate limits, so pause and go round again
        rows = await asyncio.to_thread(run, backend)
        hits = [clean_hit(r["href"], r.get("title", ""), r.get("body", "")) for r in rows if _usable(str(r.get("href", "")))]
        if len(hits) >= MIN_RESULTS:
            return hits
    return []


async def live_fetch(url: str) -> PageRecord:
    """Fetch and render a page. Status 0 means the request itself failed."""
    r = None
    for ua in (USER_AGENT, FALLBACK_USER_AGENT):
        try:
            async with httpx.AsyncClient(follow_redirects=True, timeout=20, headers={"User-Agent": ua}) as client:
                r = await client.get(url)
        except httpx.HTTPError:
            continue
        if r.status_code not in (403, 429):
            break
    if r is None:
        return PageRecord(url=url, status=0, document=None, title=None)

    ctype = r.headers.get("content-type", "").split(";")[0].strip().lower()
    if r.status_code != 200:
        return PageRecord(url=url, status=r.status_code, document=None, title=None, content_type=ctype)
    if ctype in ("text/html", "application/xhtml+xml"):
        doc, title = html_to_document(r.text, str(r.url))
        return PageRecord(url=url, status=200, document=doc, title=title, content_type=ctype, html=r.text, final_url=str(r.url))
    if ctype == "application/pdf":
        text = pdf_to_text(r.content)
        if text is None:
            return PageRecord(url=url, status=415, document=None, title=None, content_type=ctype)
        return PageRecord(url=url, status=200, document=text, title=None, content_type=ctype, final_url=str(r.url))
    if ctype.startswith("text/"):
        return PageRecord(url=url, status=200, document=r.text, title=None, content_type=ctype, final_url=str(r.url))
    return PageRecord(url=url, status=415, document=None, title=None, content_type=ctype)


def pdf_to_text(data: bytes) -> str | None:
    """Claude's native fetch reads PDFs; the text layer is the closest a client tool can get."""
    import io

    from pypdf import PdfReader

    try:
        pages = [page.extract_text() or "" for page in PdfReader(io.BytesIO(data)).pages]
    except Exception:
        return None
    text = "\n\n".join(p.replace("\xa0", " ").strip() for p in pages if p.strip())
    return text or None
