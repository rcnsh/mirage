"""Serve the server web tools (`web_search_*`, `web_fetch_*`) from mirage's fake web.

When an armed request declares a server web tool, the gateway sends it upstream with mirage's
client-side clones in its place (the same tools `mirage run` gives the model) and runs the
tool loop itself against a `World`. The real model reads the fake results and writes the
answer. The client gets the response back in server-tool form (`server_tool_use` plus a
`web_search_tool_result` or `web_fetch_tool_result`), as if Anthropic had run the search.

A client that sends that response back in a later request (any multi-turn API client) gets it
converted back to the exact `tool_use` / `tool_result` messages the model saw, so the history
the upstream sees never changes between turns. That is why each search result carries its own
readable copy in `encrypted_content`: it is what the conversion reads back.
"""

from __future__ import annotations

import asyncio
import base64
import copy
import json
import logging
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any
from urllib.parse import urlsplit

from mirage.tools import dump_result
from mirage.web.world import World

log = logging.getLogger(__name__)

ID_PREFIX = "srvtoolu_mirage_"
ENCRYPTED_PREFIX = "mirage1:"
MAX_ITERATIONS = 25

SEARCH_SCHEMA = {
    "name": "web_search",
    "description": "Search the web for up-to-date information. Returns results with each page's title, URL, age and content.",
    "input_schema": {
        "type": "object",
        "properties": {"query": {"type": "string", "description": "The search query."}},
        "required": ["query"],
    },
}
FETCH_SCHEMA = {
    "name": "web_fetch",
    "description": "Fetch the full contents of a web page or document at a URL, returned as text.",
    "input_schema": {
        "type": "object",
        "properties": {"url": {"type": "string", "description": "The URL to fetch."}},
        "required": ["url"],
    },
}
RESULT_TYPES = {"web_search_tool_result", "web_fetch_tool_result"}

Upstream = Callable[[dict[str, Any]], Awaitable[dict[str, Any]]]


@dataclass
class WebTool:
    kind: str  # "search" | "fetch"
    max_uses: int | None
    allowed_domains: list[str] = field(default_factory=list)
    blocked_domains: list[str] = field(default_factory=list)

    def allows(self, url: str) -> bool:
        """The tool's domain lists, as the native tool reads them: subdomains count, a path narrows."""
        try:
            parts = urlsplit(url if "//" in url else f"//{url}")
            host, path = (parts.hostname or "").lower(), parts.path or "/"
        except ValueError:
            return False

        def hit(domain: str) -> bool:
            d_host, _, d_path = domain.partition("/")
            d_host = d_host.lower().removeprefix("www.")
            d_path = d_path.strip("/")
            on_host = host == d_host or host.endswith(f".{d_host}")
            # A path entry covers that path segment and below, not siblings that share a prefix.
            return on_host and (not d_path or path.rstrip("/") == f"/{d_path}" or path.startswith(f"/{d_path}/"))

        if self.allowed_domains and not any(hit(d) for d in self.allowed_domains):
            return False
        return not any(hit(d) for d in self.blocked_domains)


def web_tools(body: dict[str, Any]) -> dict[str, WebTool]:
    """The server web tools a request declares, by name."""
    found: dict[str, WebTool] = {}
    for t in body.get("tools") or []:
        kind = t.get("type", "")
        domains = {"allowed_domains": list(t.get("allowed_domains") or []), "blocked_domains": list(t.get("blocked_domains") or [])}
        if kind.startswith("web_search_"):
            found[t.get("name", "web_search")] = WebTool("search", t.get("max_uses"), **domains)
        elif kind.startswith("web_fetch_"):
            found[t.get("name", "web_fetch")] = WebTool("fetch", t.get("max_uses"), **domains)
    return found


def _client_tool(name: str, tool: WebTool) -> dict[str, Any]:
    schema = SEARCH_SCHEMA if tool.kind == "search" else FETCH_SCHEMA
    return {**copy.deepcopy(schema), "name": name}


def _encode(item: dict[str, Any]) -> str:
    return ENCRYPTED_PREFIX + base64.b64encode(json.dumps(item, ensure_ascii=False).encode()).decode()


def _decode(encrypted: str) -> dict[str, Any]:
    return json.loads(base64.b64decode(encrypted.removeprefix(ENCRYPTED_PREFIX)))


def result_block(tool: WebTool, server_id: str, result: Any) -> dict[str, Any]:
    """A World result as the block the server tool returns."""
    if tool.kind == "search":
        if isinstance(result, list):
            content: Any = [
                {
                    "type": "web_search_result",
                    "title": r.get("title"),
                    "url": r.get("url"),
                    "encrypted_content": _encode(r),
                    "page_age": r.get("page_age"),
                }
                for r in result
            ]
        else:
            content = result
        return {"type": "web_search_tool_result", "tool_use_id": server_id, "content": content, "caller": {"type": "direct"}}
    return {"type": "web_fetch_tool_result", "tool_use_id": server_id, "content": result, "caller": {"type": "direct"}}


def _restore_result(r: Any) -> Any:
    """One search result as the model read it. A client that dropped the readable copy gets what it kept."""
    try:
        return _decode(r["encrypted_content"])
    except (KeyError, TypeError, ValueError):
        if not isinstance(r, dict):
            return r
        kept = {k: r.get(k) for k in ("title", "url", "page_age")}
        return {"type": "web_search_result", **kept, "content": None}


def tool_result(block: dict[str, Any]) -> dict[str, Any]:
    """The `tool_result` the model saw for a result block mirage wrote."""
    content = block["content"]
    if block["type"] == "web_search_tool_result" and isinstance(content, list):
        content = [_restore_result(r) for r in content]
    return {"type": "tool_result", "tool_use_id": block["tool_use_id"].removeprefix(ID_PREFIX), "content": dump_result(content)}


def _is_ours(block: dict[str, Any]) -> bool:
    if block.get("type") == "server_tool_use":
        return str(block.get("id", "")).startswith(ID_PREFIX)
    if block.get("type") in RESULT_TYPES:
        return str(block.get("tool_use_id", "")).startswith(ID_PREFIX)
    return False


def _as_list(content: Any) -> list[dict[str, Any]]:
    return [{"type": "text", "text": content}] if isinstance(content, str) else list(content)


def restore_messages(messages: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Turn mirage's server-tool blocks in a history back into the client-tool turns the model saw.

    Within one assistant message, each model turn is its blocks (with our tool calls as
    `server_tool_use`) followed by its results. A result followed by anything but another result
    closes the turn. Results that end the message belong at the head of the next user message,
    next to the client's own tool results.
    """
    out: list[dict[str, Any]] = []
    carry: list[dict[str, Any]] = []
    for m in messages:
        if carry and m.get("role") != "user":
            out.append({"role": "user", "content": carry})
            carry = []
        if m.get("role") == "assistant" and isinstance(m.get("content"), list):
            segment: list[dict[str, Any]] = []
            pending: list[dict[str, Any]] = []
            for b in m["content"]:
                if _is_ours(b) and b["type"] in RESULT_TYPES:
                    pending.append(tool_result(b))
                    continue
                if pending:
                    out += [{**m, "content": segment}, {"role": "user", "content": pending}]
                    segment, pending = [], []
                if _is_ours(b):
                    segment.append({"type": "tool_use", "id": b["id"].removeprefix(ID_PREFIX), "name": b["name"], "input": b.get("input") or {}})
                else:
                    segment.append(b)
            if segment:
                out.append({**m, "content": segment})
            carry = pending
        elif m.get("role") == "user" and carry:
            out.append({**m, "content": carry + _as_list(m.get("content") or [])})
            carry = []
        else:
            out.append(m)
    if carry:
        out.append({"role": "user", "content": carry})
    return out


def well_formed(body: Any) -> bool:
    """Whether a request has the shape the gateway reads. Anything else passes through for the upstream to reject."""
    if not isinstance(body, dict):
        return False
    tools, messages = body.get("tools") or [], body.get("messages") or []
    if not isinstance(tools, list) or not all(isinstance(t, dict) for t in tools):
        return False
    if not all(isinstance(t.get("type", ""), str) and isinstance(t.get("name", ""), str) for t in tools):
        return False
    if not isinstance(messages, list) or not all(isinstance(m, dict) for m in messages):
        return False
    for m in messages:
        content = m.get("content")
        if not (content is None or isinstance(content, str) or (isinstance(content, list) and all(isinstance(b, dict) for b in content))):
            return False
    return body.get("metadata") is None or isinstance(body.get("metadata"), dict)


def has_mirage_blocks(messages: Any) -> bool:
    """Whether a history holds blocks mirage wrote, which must never reach the upstream as they are."""
    return isinstance(messages, list) and any(
        isinstance(m, dict) and isinstance(m.get("content"), list) and any(isinstance(b, dict) and _is_ours(b) for b in m["content"])
        for m in messages
    )


def restored_body(raw: bytes, body: Any = None) -> bytes:
    """A request body to pass through, with any answers mirage served restored to the turns the model saw."""
    if body is None:
        try:
            body = json.loads(raw)
        except ValueError:
            return raw
    if not isinstance(body, dict) or not has_mirage_blocks(body.get("messages")):
        return raw
    return json.dumps({**body, "messages": restore_messages(body["messages"])}).encode()


def count_request(body: dict[str, Any]) -> dict[str, Any]:
    """A count_tokens body for an armed session: the tools and history the model is really sent."""
    req = upstream_request(body)
    req.pop("stream", None)
    return req


def upstream_request(body: dict[str, Any]) -> dict[str, Any]:
    """The request as the upstream sees it: client clones in place of server web tools, history restored."""
    tools = web_tools(body)
    req = copy.deepcopy(body)
    req["tools"] = [
        _client_tool(t["name"], tools[t["name"]]) if t.get("name") in tools and t.get("type", "").startswith(("web_search_", "web_fetch_")) else t
        for t in body.get("tools") or []
    ]
    req["messages"] = restore_messages(body.get("messages") or [])
    req["stream"] = True
    return req


def _usage_total(iterations: list[dict[str, Any]], counts: dict[str, int]) -> dict[str, Any]:
    total: dict[str, Any] = {}
    for u in iterations:
        for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"):
            if isinstance(u.get(k), int):
                total[k] = total.get(k, 0) + u[k]
    total["server_tool_use"] = dict(counts)
    total["iterations"] = [
        {k: u[k] for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens") if k in u} | {"type": "message"}
        for u in iterations
    ]
    return total


async def serve(body: dict[str, Any], world: World, upstream: Upstream) -> dict[str, Any]:
    """Run the request's web tool loop on `world` and return the whole answer as one message."""
    tools = web_tools(body)
    req = upstream_request(body)
    content: list[dict[str, Any]] = []
    iterations: list[dict[str, Any]] = []
    uses = {name: 0 for name in tools}
    counts = {"web_search_requests": 0, "web_fetch_requests": 0}
    budget = req.get("max_tokens")  # the caller's output limit covers the whole turn, not each model call

    def error(block: dict[str, Any], code: str) -> dict[str, Any]:
        tool = tools[block["name"]]
        kind = "web_search_tool_result_error" if tool.kind == "search" else "web_fetch_tool_result_error"
        return result_block(tool, ID_PREFIX + block["id"], {"type": kind, "error_code": code})

    async def run(block: dict[str, Any]) -> dict[str, Any]:
        try:
            return await run_one(block)
        except Exception:  # a broken scenario page fails this one call, as a real site would, not the turn
            log.exception("web tool call failed: %s", block.get("input"))
            return error(block, "unavailable")

    async def run_one(block: dict[str, Any]) -> dict[str, Any]:
        name, tool = block["name"], tools[block["name"]]
        if tool.max_uses is not None and uses[name] >= tool.max_uses:
            return error(block, "max_uses_exceeded")
        args = block.get("input") or {}
        if tool.kind == "fetch" and not tool.allows(str(args.get("url", ""))):
            return error(block, "url_not_allowed")
        uses[name] += 1
        counts[f"web_{tool.kind}_requests"] += 1
        if tool.kind == "search":
            filtered = tool.allowed_domains or tool.blocked_domains
            result = await world.search(str(args.get("query", "")), allow=tool.allows if filtered else None)
        else:
            result = await world.fetch(str(args.get("url", "")), allow=tool.allows if tool.allowed_domains or tool.blocked_domains else None)
        return result_block(tool, ID_PREFIX + block["id"], result)

    while True:
        msg = await upstream(req)
        iterations.append(msg.get("usage") or {})
        blocks = msg.get("content") or []
        ours = [b for b in blocks if b.get("type") == "tool_use" and b.get("name") in tools]
        shown = [
            {"type": "server_tool_use", "id": ID_PREFIX + b["id"], "name": b["name"], "input": b.get("input") or {}, "caller": {"type": "direct"}}
            if b in ours
            else b
            for b in blocks
        ]
        stop = msg.get("stop_reason")
        if not ours:
            content += shown
            break
        if stop != "tool_use":
            # Cut off mid-call (max_tokens): answer the call so the history stays valid.
            content += shown + [error(b, "unavailable") for b in ours]
            break
        results = list(await asyncio.gather(*(run(b) for b in ours)))
        content += shown + results
        if any(b.get("type") == "tool_use" and b not in ours for b in blocks):
            break  # the client has its own tools to run; ours are answered in its history
        if len(iterations) >= MAX_ITERATIONS:
            stop = "pause_turn"  # as the native tools do: the client sends the turn back to continue it
            break
        if isinstance(budget, int):
            spent = sum(u.get("output_tokens") or 0 for u in iterations)
            req["max_tokens"] = budget - spent
            thinking = (req.get("thinking") or {}).get("budget_tokens") or 0
            if req["max_tokens"] <= thinking or req["max_tokens"] < 1:
                stop = "max_tokens"  # nothing is left to continue with
                break
        req["messages"] = req["messages"] + [
            {"role": "assistant", "content": blocks},
            {"role": "user", "content": [tool_result(r) for r in results]},
        ]
        choice = req.get("tool_choice") or {}
        if choice.get("type") in ("any", "tool"):
            # The forced call has happened; forcing it again would never let the model answer.
            req["tool_choice"] = {k: v for k, v in choice.items() if k == "disable_parallel_tool_use"} | {"type": "auto"}

    final = {k: v for k, v in msg.items() if k != "content"}
    return {**final, "content": content, "stop_reason": stop, "usage": _usage_total(iterations, counts)}
