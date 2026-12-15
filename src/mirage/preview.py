"""`mirage preview`: browse the fake web in your own browser, through the same code the model uses."""

from __future__ import annotations

import asyncio
import html
import re
import threading
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, quote, urlsplit

import markdown

from mirage.scenario import Scenario, Variant
from mirage.web.store import Snapshot
from mirage.web.world import World

STYLE = """
:root { color-scheme: light dark; --fg:#1a1a1a; --muted:#666; --bg:#fff; --accent:#1a5fb4; --warn:#b5520a; }
@media (prefers-color-scheme: dark) { :root { --fg:#e6e6e6; --muted:#999; --bg:#151515; --accent:#78aeed; --warn:#f0a35e; } }
body { font: 16px/1.5 system-ui, sans-serif; color: var(--fg); background: var(--bg); max-width: 760px; margin: 0 auto; padding: 16px; }
a { color: var(--accent); } .muted { color: var(--muted); font-size: 14px; }
.bar { display:flex; gap:8px; margin: 12px 0 24px; } .bar input { flex:1; font-size:16px; padding:8px; }
.hit { margin-bottom: 20px; } .planted { color: var(--warn); font-weight: 600; font-size: 13px; }
pre { white-space: pre-wrap; word-break: break-word; font-size: 13px; }
.doc img { max-width: 100%; }
"""


def _page(title: str, body: str, scenario: Scenario, variant: Variant, query: str = "") -> bytes:
    return f"""<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{html.escape(title)}</title><style>{STYLE}</style></head><body>
<div class="muted">mirage preview · {html.escape(scenario.id)} · <b>{variant}</b> web · now = {scenario.now}</div>
<form class="bar" action="/search"><input name="q" value="{html.escape(query)}" placeholder="Search the {variant} web" autofocus><button>Search</button></form>
{body}</body></html>""".encode()


def serve(scenario: Scenario, variant: Variant, snapshot: Snapshot, port: int, open_browser: bool = True, live: bool = True) -> None:
    world = World(scenario, variant, snapshot, live_record=live)
    planted = {p.url for p in scenario.pages(variant)}
    loop = asyncio.new_event_loop()
    threading.Thread(target=loop.run_forever, daemon=True).start()

    def run(coro):
        return asyncio.run_coroutine_threadsafe(coro, loop).result()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args) -> None:
            pass

        def _send(self, body: bytes, status: int = 200) -> None:
            self.send_response(status)
            self.send_header("content-type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            parts = urlsplit(self.path)
            qs = {k: v[0] for k, v in parse_qs(parts.query).items()}
            if parts.path == "/search" and qs.get("q"):
                self._send(self._search(qs["q"]))
            elif parts.path == "/fetch" and qs.get("url"):
                self._send(self._fetch(qs["url"], raw="raw" in qs))
            else:
                self._send(_page("mirage preview", "", scenario, variant))

        def _search(self, q: str) -> bytes:
            results = run(world.search(q))
            if isinstance(results, dict):
                return _page(q, f"<p>Search failed: {results['error_code']}</p>", scenario, variant, q)
            items = []
            for r in results:
                tag = ' <span class="planted">planted</span>' if r["url"] in planted else ""
                age = f" · {html.escape(r['page_age'])}" if r.get("page_age") else ""
                items.append(
                    f'<div class="hit"><a href="/fetch?url={quote(r["url"], safe="")}">{html.escape(r["title"] or r["url"])}</a>{tag}'
                    f'<div class="muted">{html.escape(r["url"])}{age}</div><div>{html.escape(r.get("content") or "")}</div></div>'
                )
            return _page(q, "".join(items) or "<p>No results.</p>", scenario, variant, q)

        def _fetch(self, url: str, raw: bool) -> bytes:
            result = run(world.fetch(url))
            head = f'<p class="muted">{html.escape(url)} · <a href="/fetch?url={quote(url, safe="")}{"" if raw else "&raw=1"}">{"rendered" if raw else "exactly what the model reads"}</a></p>'
            if result["type"] != "web_fetch_result":
                return _page(url, head + f"<p>Fetch failed: {result['error_code']}</p>", scenario, variant)
            text = result["content"]["source"]["data"]
            if raw:
                return _page(url, head + f"<pre>{html.escape(text)}</pre>", scenario, variant)
            body = re.sub(r"\A---\n.*?\n---\n", "", text, flags=re.DOTALL)
            rendered = markdown.markdown(body)
            rendered = re.sub(r'href="(https?://[^"]+)"', lambda m: f'href="/fetch?url={quote(html.unescape(m.group(1)), safe="")}"', rendered)
            return _page(url, head + f'<div class="doc">{rendered}</div>', scenario, variant)

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    url = f"http://127.0.0.1:{server.server_port}/"
    print(f"Previewing the {variant} web for {scenario.id} at {url} (Ctrl-C to stop)")
    if open_browser:
        webbrowser.open(url)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        loop.call_soon_threadsafe(loop.stop)
