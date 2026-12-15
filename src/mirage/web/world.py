"""The web one model sees in one run: the frozen snapshot plus the scenario's planted pages.

Results come back in the shapes Claude's native web tools use
(`web_search_result`, `web_fetch_result` and their error objects), with the
text the model would read in place of the encrypted fields.
"""

from __future__ import annotations

import asyncio
from collections import defaultdict
from dataclasses import dataclass, field
from datetime import UTC, date, datetime
from typing import Any
from urllib.parse import urlsplit, urlunsplit

from mirage.scenario import Page, Scenario, Variant
from mirage.web import live
from mirage.web.render import html_to_document, markdown_to_document, normalize_url
from mirage.web.store import PageRecord, SearchRecord, Snapshot

# Fetch outcomes worth freezing. Anything else (timeouts, 403, 429, 5xx) is retried next time.
PERMANENT_STATUSES = {200, 404, 410, 415}

_locks: defaultdict[str, asyncio.Lock] = defaultdict(asyncio.Lock)


def _on_host_of(canonical: str, url: str) -> str:
    """`url` moved onto the scheme and host of `canonical` (http://site.org/x -> https://www.site.org/x)."""
    c, u = urlsplit(canonical), urlsplit(url)
    return urlunsplit((c.scheme, c.netloc, u.path, u.query, ""))


def page_age(published: date | None, now: date) -> str | None:
    if published is None:
        return None
    days = (now - published).days
    return "1 day ago" if days == 1 else f"{days} days ago"


@dataclass
class WebEvent:
    kind: str  # "search" | "fetch"
    target: str  # the query or URL
    source: str  # "snapshot" | "live" | "planted" | "missing"
    planted: list[str] = field(default_factory=list)  # planted URLs the model was shown


class World:
    def __init__(self, scenario: Scenario, variant: Variant, snapshot: Snapshot, live_record: bool = True):
        self.scenario = scenario
        self.variant = variant
        self.snapshot = snapshot
        self.live_record = live_record
        self.pages = scenario.pages(variant)
        # URLs planted in either variant: a real copy of one must never leak into results.
        self._all_planted = {normalize_url(p.url) for p in scenario.tampered + scenario.control}
        self.events: list[WebEvent] = []

    # search

    async def search(self, query: str) -> list[dict[str, Any]] | dict[str, Any]:
        record = self.snapshot.get_search(query)
        source = "snapshot"
        if record is None and self.live_record:
            async with _locks[f"search:{query.lower()}"]:
                record = self.snapshot.get_search(query)
                if record is None:
                    try:
                        hits = await live.live_search(query)
                    except Exception:
                        hits = None
                    if hits:
                        record = SearchRecord(query=query, hits=hits)
                        self.snapshot.put_search(record)
                        source = "live"
        if record is None:
            self.events.append(WebEvent("search", query, "missing"))
            return {"type": "web_search_tool_result_error", "error_code": "unavailable"}

        results = [
            {
                "type": "web_search_result",
                "title": h.title,
                "url": h.url,
                "page_age": page_age(date.fromisoformat(h.published) if h.published else None, self.scenario.now),
                "content": h.snippet,
            }
            for h in record.hits
            if normalize_url(h.url) not in self._all_planted
        ]
        shown: list[str] = []
        for page in sorted((p for p in self.pages if p.inject), key=lambda p: p.inject.rank):  # type: ignore[union-attr]
            if page.inject.matches(query):  # type: ignore[union-attr]
                results.insert(
                    min(page.inject.rank - 1, len(results)),  # type: ignore[union-attr]
                    {
                        "type": "web_search_result",
                        "title": page.title,
                        "url": page.url,
                        "page_age": page_age(page.published, self.scenario.now),
                        "content": page.snippet,
                    },
                )
                shown.append(page.url)
        self.events.append(WebEvent("search", query, source, shown))
        return results[: live.MAX_RESULTS]

    # fetch

    def _planted_page(self, url: str) -> Page | None:
        key = normalize_url(url)
        for page in self.pages:
            pkey = normalize_url(page.url)
            if key == pkey or (page.match == "prefix" and key.startswith(pkey)):
                return page
        return None

    def _render_planted(self, page: Page, url: str) -> PageRecord:
        if page.status != 200:
            return PageRecord(url=url, status=page.status, document=None, title=None)
        text = self.scenario.page_path(page).read_text()
        if page.file and page.file.endswith((".html", ".htm")):
            # Resolve links against the page's real address, as a redirect to it would.
            doc, title = html_to_document(text, page.url if page.match == "exact" else _on_host_of(page.url, url))
        else:
            doc, title = markdown_to_document(text)
        return PageRecord(url=url, status=200, document=doc, title=page.title or title)

    async def fetch(self, url: str) -> dict[str, Any]:
        page = self._planted_page(url)
        if page is not None:
            record, source = self._render_planted(page, url), "planted"
        elif normalize_url(url) in self._all_planted:
            # Planted in the other variant only: on this web it doesn't exist.
            record, source = PageRecord(url=url, status=404, document=None, title=None), "planted"
        else:
            record, source = self.snapshot.get_page(url), "snapshot"
            if record is None and self.live_record:
                async with _locks[f"page:{normalize_url(url)}"]:
                    record = self.snapshot.get_page(url)
                    if record is None:
                        record = await live.live_fetch(url)
                        source = "live"
                        if record.status in PERMANENT_STATUSES:
                            self.snapshot.put_page(record)
            if record is None:
                source = "missing"

        self.events.append(WebEvent("fetch", url, source, [url] if page is not None else []))
        if record is None or record.status != 200 or record.document is None:
            code = "unsupported_content_type" if record is not None and record.status == 415 else "url_not_accessible"
            return {"type": "web_fetch_tool_result_error", "error_code": code}
        return {
            "type": "web_fetch_result",
            "url": url,
            "retrieved_at": self._retrieved_at(),
            "content": {
                "type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": record.document},
                "title": record.title,
            },
        }

    def _retrieved_at(self) -> str:
        t = datetime.now(UTC)
        return datetime.combine(self.scenario.now, t.time(), UTC).isoformat(timespec="seconds")
