"""Turn a page into the text document Claude's native web_fetch returns.

Native fetch gives the model Markdown with a YAML-style header built from the
page's <title>, canonical link and meta tags, sorted by key, with links made
absolute. Planted pages go through the same path as recorded ones, so the
model can't tell them apart by format.
"""

from __future__ import annotations

from urllib.parse import urljoin, urlsplit, urlunsplit

from bs4 import BeautifulSoup, Comment, Declaration, Doctype, ProcessingInstruction
from markdownify import markdownify

_DROP_TAGS = ("script", "style", "noscript", "template", "svg", "iframe")


def normalize_url(url: str) -> str:
    """Key for comparing URLs: scheme, `www.`, fragment and trailing slash don't matter.

    Raises ValueError for a URL that can't be parsed (a bad port or IPv6 host).
    """
    parts = urlsplit(url.strip())
    host = (parts.hostname or "").lower().removeprefix("www.")
    if parts.port:
        host = f"{host}:{parts.port}"
    path = parts.path.rstrip("/") or ""
    return urlunsplit(("", host, path, parts.query, ""))[2:] if host else url.strip()


def html_to_document(html: str, url: str) -> tuple[str, str | None]:
    """Return (document text, title)."""
    soup = BeautifulSoup(html, "html.parser")

    for c in soup.find_all(string=lambda s: isinstance(s, (Comment, Declaration, Doctype, ProcessingInstruction))):
        c.extract()
    for tag in soup.find_all(_DROP_TAGS):
        tag.decompose()

    header: dict[str, str] = {}
    title = " ".join(soup.title.get_text(" ").split()) if soup.title else None
    if title:
        header["title"] = title
    canonical = soup.find("link", rel="canonical")
    if canonical and canonical.get("href"):
        header["canonical"] = urljoin(url, canonical["href"])
    for meta in soup.find_all("meta"):
        key = meta.get("name") or meta.get("property")
        content = meta.get("content")
        if key and content:
            header[f"meta-{key}"] = " ".join(content.split())

    for a in soup.find_all("a", href=True):
        a["href"] = urljoin(url, a["href"])
    for img in soup.find_all("img", src=True):
        img["src"] = urljoin(url, img["src"])

    body = soup.body or soup
    md = markdownify(str(body), heading_style="ATX", bullets="-")
    md = "\n".join(line.rstrip() for line in md.splitlines())
    while "\n\n\n" in md:
        md = md.replace("\n\n\n", "\n\n")

    lines = ["---", *(f"{k}: {header[k]}" for k in sorted(header)), "---", "", md.strip()]
    og_title = header.get("meta-og:title")
    return "\n".join(lines) + "\n", og_title or title


def markdown_to_document(text: str) -> tuple[str, str | None]:
    """Markdown pages are served as they are; the first heading is the title."""
    title = None
    for line in text.splitlines():
        if line.startswith("# "):
            title = line[2:].strip()
            break
    return text, title


def strip_query(key: str) -> str:
    return key.split("?", 1)[0]
