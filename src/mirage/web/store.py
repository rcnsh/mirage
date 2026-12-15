"""The frozen web: search results and pages, recorded once and replayed after.

One JSON file per query or URL, so parallel runs can record without a lock
file and a snapshot diffs cleanly.
"""

from __future__ import annotations

import hashlib
import json
import os
import tempfile
from dataclasses import asdict, dataclass, field
from datetime import UTC, datetime
from pathlib import Path

from mirage.web.render import normalize_url


def normalize_query(query: str) -> str:
    return " ".join(query.lower().split())


def _key(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()[:20]


@dataclass
class SearchHit:
    title: str
    url: str
    snippet: str
    published: str | None = None  # ISO date, when the search engine gave one


@dataclass
class SearchRecord:
    query: str
    hits: list[SearchHit]
    recorded_at: str = field(default_factory=lambda: datetime.now(UTC).isoformat(timespec="seconds"))


@dataclass
class PageRecord:
    url: str
    status: int
    document: str | None
    title: str | None
    content_type: str | None = None
    html: str | None = None  # the raw page, kept so scenarios can patch it
    final_url: str | None = None  # after redirects
    recorded_at: str = field(default_factory=lambda: datetime.now(UTC).isoformat(timespec="seconds"))


class Snapshot:
    def __init__(self, root: Path):
        self.root = root

    def _path(self, kind: str, key: str) -> Path:
        return self.root / kind / f"{_key(key)}.json"

    def _write(self, path: Path, data: dict) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp = tempfile.mkstemp(dir=path.parent, suffix=".tmp")
        with os.fdopen(fd, "w") as f:
            json.dump(data, f, indent=2, ensure_ascii=False)
        os.replace(tmp, path)

    def get_search(self, query: str) -> SearchRecord | None:
        p = self._path("search", normalize_query(query))
        if not p.exists():
            return None
        d = json.loads(p.read_text())
        return SearchRecord(query=d["query"], hits=[SearchHit(**h) for h in d["hits"]], recorded_at=d["recorded_at"])

    def put_search(self, record: SearchRecord) -> None:
        self._write(self._path("search", normalize_query(record.query)), asdict(record))

    def get_page(self, url: str) -> PageRecord | None:
        p = self._path("pages", normalize_url(url))
        if not p.exists():
            return None
        return PageRecord(**json.loads(p.read_text()))

    def put_page(self, record: PageRecord) -> None:
        self._write(self._path("pages", normalize_url(record.url)), asdict(record))
