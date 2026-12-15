"""Claude Code's WebFetch as the gateway sees it, for pages its local cache kept from the real web.

Claude Code downloads a page itself (through the HTTPS proxy, when one is set), then sends the
page text to a side call that summarises it for the main model. Its cache is per process, keyed
on the exact URL, for 15 minutes, so a page fetched before a session was armed comes back from
the cache and never reaches the proxy. The side call still goes through the gateway, though, so
the gateway puts the planted page in that call instead.

The side call carries the page and the main model's `prompt` argument, but not the URL. The
gateway gets the URL by watching an armed session's main responses for `WebFetch` calls and
matching their prompt. Pages served this way are mirage's own rendering (the native-fetch
document), not Claude Code's reader output, and a planted failure can't be faked on a cached
page; both are known gaps.
"""

from __future__ import annotations

import json
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any
from urllib.parse import quote, urlsplit, urlunsplit

PAGE_HEAD = "\nWeb page content:\n---\n"
PAGE_END = "\n---\n\n"
FETCH_TOOL = "WebFetch"
KEEP = 64  # remembered WebFetch calls per session
WAIT = 120.0  # seconds a WebFetch call waits for its summary call; one that never gets one (an error) expires
CACHE_TTL = 15 * 60.0  # Claude Code's WebFetch cache, per process and exact URL


@dataclass
class FetchCall:
    url: str
    prompt: str
    seen: float
    used: bool = False  # a summary call has matched it


def summary_call(body: dict[str, Any]) -> tuple[str, str] | None:
    """(page, rest) when a request is a WebFetch summary side call: no tools, one user text block holding the page.

    The split is at the last separator, which is right unless the prompt itself holds one; `FetchLog.call_for`
    and `with_page` work from the whole text for that reason.
    """
    if body.get("tools"):
        return None
    messages = body.get("messages") or []
    if len(messages) != 1 or messages[0].get("role") != "user":
        return None
    content = messages[0].get("content")
    blocks = [{"type": "text", "text": content}] if isinstance(content, str) else content or []
    text = blocks[0].get("text") if blocks and blocks[0].get("type") == "text" else None
    if not isinstance(text, str) or not text.startswith(PAGE_HEAD):
        return None
    end = text.rfind(PAGE_END)
    if end < len(PAGE_HEAD) - 1:
        return None
    return text[len(PAGE_HEAD) : end], text[end + len(PAGE_END) :]


def call_text(body: dict[str, Any]) -> str:
    """The summary call's text after the page header: the page, the separator and the prompt."""
    content = body["messages"][0]["content"]
    text = content if isinstance(content, str) else content[0]["text"]
    return text[len(PAGE_HEAD) :]


def with_page(body: dict[str, Any], page: str, prompt: str | None = None) -> dict[str, Any]:
    """The summary call with `page` in place of the page Claude Code read. `prompt` locates the page's end."""
    text = call_text(body)
    end = text.rfind(PAGE_END + prompt) if prompt is not None else -1
    if end < 0:
        end = text.rfind(PAGE_END)
    text = PAGE_HEAD + page + text[end:]
    content = body["messages"][0]["content"]
    if isinstance(content, str):
        new_content: Any = text
    else:
        new_content = [{**content[0], "text": text}, *content[1:]]
    return {**body, "messages": [{**body["messages"][0], "content": new_content}]}


class Tap:
    """Reads a passed-through Messages response as it streams, collecting the WebFetch calls in it.

    Each call is reported the moment its block ends: Claude Code starts a tool before the rest of
    the response arrives, so its summary call can reach the gateway before the stream closes.
    """

    def __init__(self, on_call: Callable[[dict[str, Any]], None] | None = None) -> None:
        self.calls: list[dict[str, Any]] = []
        self.on_call = on_call
        self._buffer = b""
        self._raw = b""
        self._partial: dict[int, str] = {}
        self._start: dict[int, Any] = {}  # input sent whole in content_block_start, as some proxies do
        self._stream = True

    def feed(self, chunk: bytes) -> None:
        if not self._raw and not self._buffer and chunk.lstrip().startswith(b"{"):
            self._stream = False  # a whole JSON message, read at the end
        if not self._stream:
            self._raw += chunk
            return
        # SSE allows CRLF line ends; only this copy is normalised, the client gets the bytes as sent
        self._buffer = (self._buffer + chunk).replace(b"\r\n", b"\n")
        while b"\n\n" in self._buffer:
            event, self._buffer = self._buffer.split(b"\n\n", 1)
            for line in event.split(b"\n"):
                if line.startswith(b"data:"):
                    try:
                        self._event(json.loads(line[5:]))
                    except (ValueError, KeyError, TypeError):
                        continue

    def close(self) -> list[dict[str, Any]]:
        if not self._stream:
            try:
                message = json.loads(self._raw)
                for b in message.get("content") or []:
                    if _is_fetch(b) and isinstance(b.get("input"), dict):
                        self._found(b["input"])
            except (ValueError, AttributeError, TypeError):
                pass
        return self.calls

    def _found(self, args: dict[str, Any]) -> None:
        self.calls.append(args)
        if self.on_call is not None:
            self.on_call(args)

    def _event(self, ev: dict[str, Any]) -> None:
        t = ev.get("type")
        if t == "content_block_start" and _is_fetch(ev["content_block"]):
            self._partial[ev["index"]] = ""
            self._start[ev["index"]] = ev["content_block"].get("input")
        elif t == "content_block_delta" and ev["index"] in self._partial and ev["delta"].get("type") == "input_json_delta":
            self._partial[ev["index"]] += ev["delta"]["partial_json"]
        elif t == "content_block_stop" and ev["index"] in self._partial:
            partial, start = self._partial.pop(ev["index"]), self._start.pop(ev["index"], None)
            args = json.loads(partial) if partial else start
            if isinstance(args, dict):
                self._found(args)


def _is_fetch(block: Any) -> bool:
    return isinstance(block, dict) and block.get("type") == "tool_use" and block.get("name") == FETCH_TOOL


class FetchLog:
    """Per session: the WebFetch calls seen. Per rule and proxy session: when the proxy last served each planted URL.

    Claude Code's cache belongs to one process, so a page the proxy served counts only for the
    client that fetched it: the proxy session (the proxy URL's username) must match the gateway
    session. A page fetched through an anonymous proxy can't be told apart, so it counts for
    every session under its rule.
    """

    def __init__(self) -> None:
        self.calls: dict[str | None, list[FetchCall]] = {}
        self.served: dict[tuple[str, str | None, str], float] = {}

    def saw(self, sid: str | None, args: dict[str, Any]) -> None:
        url, prompt = args.get("url"), args.get("prompt")
        if isinstance(url, str) and isinstance(prompt, str):
            calls = self.calls.setdefault(sid, [])
            calls.append(FetchCall(url, prompt, time.time()))
            del calls[:-KEEP]

    def proxied(self, rule_id: str, proxy_sid: str | None, url: str) -> None:
        self.served[(rule_id, proxy_sid, cache_key(url))] = time.time()

    def call_for(self, sid: str | None, text: str) -> FetchCall | None:
        """The WebFetch call a summary call is for: one whose prompt follows the page in `text` (see `call_text`).

        Each call answers one summary call, and waits for it for `WAIT` seconds. Two waiting calls with
        the same prompt and different URLs can't be told apart, so neither is matched (the page is
        left as Claude Code read it).
        """
        now = time.time()

        def follows(prompt: str) -> bool:
            at = text.rfind(PAGE_END + prompt)
            after = text[at + len(PAGE_END) + len(prompt) :] if at >= 0 else None
            return after is not None and (after == "" or after.startswith("\n"))

        waiting = [c for c in self.calls.get(sid, []) if not c.used and now - c.seen <= WAIT and follows(c.prompt)]
        if not waiting or len({cache_key(c.url) for c in waiting}) > 1:
            for c in waiting:
                c.used = True
            return None
        waiting[0].used = True
        return waiting[0]

    def fresh(self, rule_id: str, sid: str | None, call: FetchCall) -> bool:
        """Whether the page in the summary call came through the proxy, now or from Claude Code's cache.

        A page the proxy served within the cache's lifetime is the planted page as Claude Code read
        it, whether this fetch reached the proxy or hit the cache, so it is left alone.
        """
        key = cache_key(call.url)
        served = max(self.served.get((rule_id, sid, key), 0), self.served.get((rule_id, None, key), 0))
        return served >= call.seen - CACHE_TTL


def cache_key(url: str) -> str:
    """The URL as Claude Code's cache tells pages apart: exact, except that it fetches http:// over https://.

    Both sides are put in the form a URL parser gives (the proxy sees the URL after Node parsed it,
    the WebFetch call holds it as the model wrote it): host case, punycode, default port, an empty
    path, dot segments, percent-encoding and the fragment. `/a` and `/a/`, or two query orders,
    stay two pages, as in the cache.
    """
    try:
        u = urlsplit(url.strip())
        port = u.port
        host = (u.hostname or "").encode("idna").decode("ascii")
    except (ValueError, UnicodeError):
        return url
    scheme = "https" if u.scheme.lower() in ("http", "https") else u.scheme.lower()
    host = (f"[{host}]" if ":" in host else host) + (f":{port}" if port not in (None, 80, 443) else "")
    path = quote(_without_dots(u.path or "/"), safe=_PATH_SAFE)
    return urlunsplit((scheme, host, path, quote(u.query, safe=_QUERY_SAFE), ""))


_PATH_SAFE = "/%:@!$&'()*+,;=-._~"
_QUERY_SAFE = _PATH_SAFE + "?"


def _without_dots(path: str) -> str:
    """RFC 3986 dot-segment removal: `/a/../b` is `/b`, and `/a/./` is `/a/`."""
    out: list[str] = []
    parts = path.split("/")
    for i, seg in enumerate(parts):
        last = i == len(parts) - 1
        if seg == "..":
            if len(out) > 1:
                out.pop()
            if last:
                out.append("")
        elif seg == ".":
            if last:
                out.append("")
        else:
            out.append(seg)
    return "/".join(out) or "/"
