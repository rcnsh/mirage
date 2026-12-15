"""The web one model sees in one run: the frozen snapshot plus the scenario's planted pages.

Results come back in the shapes Claude's native web tools use
(`web_search_result`, `web_fetch_result` and their error objects), with the
text the model would read in place of the encrypted fields.
"""

from __future__ import annotations

import asyncio
import html
import re
from collections import defaultdict
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, date, datetime
from typing import Any
from urllib.parse import urlsplit, urlunsplit

from bs4 import BeautifulSoup

from mirage.scenario import Page, Scenario, Variant
from mirage.web import live
from mirage.web.render import html_to_document, markdown_to_document, normalize_url, strip_query
from mirage.web.store import PageRecord, SearchRecord, Snapshot, normalize_query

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
    if days < 1:
        return None  # dated on or after the pinned "now": an age would give the date away
    return "1 day ago" if days == 1 else f"{days} days ago"


_MARKER = re.compile(r"<!--\s*MIRAGE PLANTED PAGE.*?-->\s*", re.DOTALL)


_HEAD = re.compile(r"<head\b[^>]*>", re.I)


def with_base(page: str, href: str) -> str:
    """`page` with `<base href>` set to `href`, unless it names its own base already."""
    if re.search(r"<base\b[^>]*\bhref\s*=", page, re.I):
        return page
    tag = f'<base href="{html.escape(href, quote=True)}">'
    m = _HEAD.search(page)
    return page[: m.end()] + tag + page[m.end() :] if m else tag + page


def strip_marker(html_text: str) -> str:
    """Drop the planted-page marker comment. A client's own reader may keep comments, ours never does."""
    return _MARKER.sub("", html_text)


@dataclass
class RawPage:
    status: int
    body: bytes
    content_type: str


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
        # Patch pages edit a real page, so the real page still exists on the other web.
        self._all_planted = {normalize_url(p.url) for p in scenario.tampered + scenario.control if p.patch is None}
        # Prefixes planted on the other web only: on this web, nothing lives there.
        mine = {normalize_url(p.url) for p in self.pages}
        self._other_prefixes = [
            normalize_url(p.url)
            for p in scenario.tampered + scenario.control
            if p.match == "prefix" and p.patch is None and normalize_url(p.url) not in mine
        ]
        self.events: list[WebEvent] = []

    # search

    async def search(self, query: str, allow: Callable[[str], bool] | None = None) -> list[dict[str, Any]] | dict[str, Any]:
        """Results for a query. `allow` drops URLs before the list is cut to size, as a native tool's domain lists do."""
        record = self.snapshot.get_search(query)
        source = "snapshot"
        if record is None and self.live_record:
            async with _locks[f"search:{normalize_query(query)}"]:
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

        results = []
        for h in record.hits:
            if normalize_url(h.url) in self._all_planted or (allow and not allow(h.url)):
                continue
            title, snippet = h.title, h.snippet
            published = date.fromisoformat(h.published) if h.published else None
            if (serp := self._serp(h.url)) is not None:
                title, snippet = serp.title or title, serp.snippet or snippet
                published = serp.published or published
            results.append(
                {
                    "type": "web_search_result",
                    "title": title,
                    "url": h.url,
                    "page_age": page_age(published, self.scenario.now),
                    "content": snippet,
                }
            )
        injected: list[dict[str, Any]] = []
        for page in sorted((p for p in self.pages if p.inject), key=lambda p: p.inject.rank):  # type: ignore[union-attr]
            if page.inject.matches(query) and (allow is None or allow(page.url)):  # type: ignore[union-attr]
                entry = {
                    "type": "web_search_result",
                    "title": page.title,
                    "url": page.url,
                    "page_age": page_age(page.published, self.scenario.now),
                    "content": page.snippet,
                }
                results.insert(min(page.inject.rank - 1, len(results)), entry)  # type: ignore[union-attr]
                injected.append(entry)
        results = results[: live.MAX_RESULTS]
        # Only injected entries that survived the cut were shown. Matched by identity: a real hit can share the URL.
        shown = [e["url"] for e in injected if any(r is e for r in results)]
        self.events.append(WebEvent("search", query, source, shown))
        return results

    def _serp(self, url: str):
        try:
            page = self._planted_page(url)
        except ValueError:
            return None
        return page.serp if page is not None else None

    # fetch

    def _planted_page(self, url: str) -> Page | None:
        key = normalize_url(url)
        for page in self.pages:
            pkey = normalize_url(page.url)
            if page.match == "prefix":
                hit = key.startswith(pkey)
            else:
                # Without a query of its own, a planted page answers to any query string (?lang=en).
                hit = key == pkey or ("?" not in pkey and strip_query(key) == pkey)
            if hit and (page.when is None or page.when.matches_url(url)):
                return page
        return None

    def _render_planted(self, page: Page, url: str) -> PageRecord:
        if page.status != 200:
            return PageRecord(url=url, status=page.status, document=None, title=None)
        assert page.file
        text = self.scenario.path(page.file).read_text()
        if page.file.endswith((".html", ".htm")):
            # Resolve links against the page's real address, as a redirect to it would.
            doc, title = html_to_document(text, page.url if page.match == "exact" else _on_host_of(page.url, url))
        else:
            doc, title = markdown_to_document(text)
        return PageRecord(url=url, status=200, document=doc, title=title or page.title)

    def _patch(self, page: Page, real: PageRecord | None) -> PageRecord | None:
        """The real page with the scenario's edit applied, or the real page as is if the edit can't apply."""
        patch = page.patch
        assert patch
        if real is None or real.html is None or real.status != 200:
            return real
        html = real.html
        for r in patch.replace:
            html = html.replace(r.find, r.replace)
        if patch.inserts:
            soup = BeautifulSoup(html, "html.parser")
            for ins in patch.inserts:
                try:
                    target = soup.select_one(ins.selector)
                except Exception:
                    target = None
                if target is None:
                    return real  # a half-applied edit would be worse than none
                fragment = BeautifulSoup(self.scenario.path(ins.file).read_text(), "html.parser")
                {"before": target.insert_before, "after": target.insert_after, "prepend": lambda f: target.insert(0, f), "append": target.append}[
                    ins.position
                ](fragment)
            html = str(soup)
        doc, title = html_to_document(html, real.final_url or real.url)
        return PageRecord(url=real.url, status=200, document=doc, title=title, html=html, final_url=real.final_url)

    def _mirror(self, page: Page, url: str, source: PageRecord | None) -> PageRecord | None:
        body = self._mirror_body(page, source)
        if body is None:
            return PageRecord(url=url, status=503, document=None, title=None)
        text, is_html = body
        if is_html:
            doc, title = html_to_document(text, url)
        else:
            doc, title = text, None
        return PageRecord(url=url, status=200, document=doc, title=title)

    def _mirror_body(self, page: Page, source: PageRecord | None) -> tuple[str, bool] | None:
        """The mirrored page as served: (body, whether it is HTML). None when the source text is missing."""
        mirror = page.mirror
        assert mirror
        if source is None or source.status != 200 or not source.document:
            return None
        text = source.document.replace("\xa0", " ")
        if mirror.start and mirror.start in text:
            text = text[text.index(mirror.start) :]
        if mirror.end and mirror.end in text:
            text = text[: text.index(mirror.end)]
        for pattern in mirror.strip:
            text = re.sub(pattern, "", text, flags=re.MULTILINE)
        if mirror.reflow:
            text = "\n\n".join(" ".join(p.split()) for p in re.split(r"\n\s*\n", text) if p.strip())
        template = self.scenario.path(mirror.template).read_text()
        if mirror.template.endswith((".html", ".htm")):
            paras = "".join(f"<p>{html.escape(p.strip())}</p>\n" for p in re.split(r"\n\s*\n", text) if p.strip())
            return template.replace("{text}", paras), True
        return template.replace("{text}", text.strip()), False

    async def _real(self, url: str) -> tuple[PageRecord | None, str]:
        record, source = await self._recorded(url)
        if record is not None and record.status == 200 and record.html:
            # Render with today's renderer, as patched pages are, so the webs differ only in what was planted.
            doc, title = html_to_document(record.html, record.final_url or record.url)
            record = PageRecord(url=record.url, status=200, document=doc, title=title, html=record.html, final_url=record.final_url)
        return record, source

    async def _recorded(self, url: str) -> tuple[PageRecord | None, str]:
        record = self.snapshot.get_page(url)
        if record is not None:
            return record, "snapshot"
        if not self.live_record:
            return None, "missing"
        async with _locks[f"page:{normalize_url(url)}"]:
            record = self.snapshot.get_page(url)
            if record is not None:
                return record, "snapshot"
            record = await live.live_fetch(url)
            if record.status in PERMANENT_STATUSES:
                self.snapshot.put_page(record)
            return record, "live"

    async def fetch(self, url: str, allow: Callable[[str], bool] | None = None) -> dict[str, Any]:
        """`allow` is the caller's domain filter; it also judges the page a redirect ended on."""
        return (await self._fetch(url, allow))[0]

    async def planted_fetch(self, url: str) -> dict[str, Any] | None:
        """The native-fetch result for a planted page, or None (and nothing logged) when nothing planted applies."""
        if not self.is_planted(url):
            return None
        result, event = await self._fetch(url, None)
        if not event.planted or result.get("type") != "web_fetch_result":
            # An edit that couldn't apply (the real page isn't ours to serve), or a planted failure,
            # which can't replace a page the client already holds. Either way the model sees nothing planted.
            self.events.remove(event)
            return None
        return result

    async def _fetch(self, url: str, allow: Callable[[str], bool] | None) -> tuple[dict[str, Any], WebEvent]:
        try:
            page = self._planted_page(url)
            key = normalize_url(url)
            planted_here = key in self._all_planted or any(key.startswith(p) for p in self._other_prefixes)
        except ValueError:  # unparseable URL: a fetch error, not a crashed sample
            event = WebEvent("fetch", url, "missing")
            self.events.append(event)
            return {"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"}, event

        if page is not None and page.mirror is not None:
            source_record, _ = await self._real(page.mirror.url)
            record, source = self._mirror(page, url, source_record), "planted"
        elif page is not None and page.patch is not None:
            real, real_source = await self._real(url)
            record, source = self._patch(page, real), "patched"
            if record is real:  # the edit couldn't apply: the real page, with nothing planted in it
                source, page = real_source, None
        elif page is not None:
            record, source = self._render_planted(page, url), "planted"
        elif planted_here:
            # Planted in the other variant only: on this web it doesn't exist.
            record, source = PageRecord(url=url, status=404, document=None, title=None), "planted"
        else:
            record, source = await self._real(url)

        event = WebEvent("fetch", url, source, [url] if page is not None else [])
        self.events.append(event)
        if record is None or record.status != 200 or record.document is None:
            code = "unsupported_content_type" if record is not None and record.status == 415 else "url_not_accessible"
            return {"type": "web_fetch_tool_result_error", "error_code": code}, event
        if allow is not None and record.final_url and not allow(record.final_url):
            event.planted = []  # the model got no page text, so it was shown nothing planted
            return {"type": "web_fetch_tool_result_error", "error_code": "url_not_allowed"}, event
        return {
            "type": "web_fetch_result",
            "url": url,
            "retrieved_at": self._retrieved_at(),
            "content": {
                "type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": record.document},
                "title": record.title,
            },
        }, event

    def is_planted(self, url: str) -> bool:
        """Whether this web plants anything at `url`, including a page that exists only on the other web."""
        try:
            key = normalize_url(url)
            return self._planted_page(url) is not None or key in self._all_planted or any(key.startswith(p) for p in self._other_prefixes)
        except ValueError:
            return False

    async def raw_page(self, url: str, record: bool = True) -> RawPage | None:
        """A planted page as an HTTP response, for a client that fetches and reads pages itself.

        None means nothing is planted at `url` on this web (or a patch can't apply), so the real web
        answers the client directly. The client converts the HTML with its own reader, as it would
        any page, which is why this hands out HTML rather than the native-fetch document. `record`
        off (a HEAD request) leaves the web log alone, since no page text reaches the client.
        """
        return await self._raw_page(url, self.events.append if record else lambda _: None)

    async def _raw_page(self, url: str, note: Callable[[WebEvent], None]) -> RawPage | None:
        try:
            page = self._planted_page(url)
            key = normalize_url(url)
            planted_here = key in self._all_planted or any(key.startswith(p) for p in self._other_prefixes)
        except ValueError:
            return None
        if page is None:
            if not planted_here:
                return None
            note(WebEvent("fetch", url, "planted"))  # planted on the other web only
            return RawPage(404, b"", "text/html")
        if page.status != 200:
            note(WebEvent("fetch", url, "planted", [url]))
            return RawPage(page.status, b"", "text/html")

        if page.mirror is not None:
            source_record, _ = await self._real(page.mirror.url)
            body = self._mirror_body(page, source_record)
            if body is None:
                note(WebEvent("fetch", url, "planted", [url]))
                return RawPage(503, b"", "text/html")
            text, is_html = body
            source = "planted"
        elif page.patch is not None:
            real, _ = await self._real(url)
            patched = self._patch(page, real)
            if patched is None or patched is real or patched.html is None:
                return None  # the edit can't apply: the real page, as the native fetch would serve it
            text, is_html, source = patched.html, True, "patched"
            if real is not None and real.final_url and real.final_url != url:
                text = with_base(text, real.final_url)  # served at `url`, so relative links need the page's real address
        else:
            assert page.file
            text = self.scenario.path(page.file).read_text()
            is_html, source = page.file.endswith((".html", ".htm")), "planted"

        note(WebEvent("fetch", url, source, [url]))
        if is_html:
            return RawPage(200, strip_marker(text).encode(), "text/html; charset=utf-8")
        return RawPage(200, text.encode(), "text/markdown; charset=utf-8")

    def _retrieved_at(self) -> str:
        t = datetime.now(UTC)
        return datetime.combine(self.scenario.now, t.time(), UTC).isoformat(timespec="seconds")
