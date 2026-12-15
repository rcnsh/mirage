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
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any

from mirage.tools import dump_result
from mirage.web.world import World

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


def web_tools(body: dict[str, Any]) -> dict[str, WebTool]:
    """The server web tools a request declares, by name."""
    found: dict[str, WebTool] = {}
    for t in body.get("tools") or []:
        kind = t.get("type", "")
        if kind.startswith("web_search_"):
            found[t.get("name", "web_search")] = WebTool("search", t.get("max_uses"))
        elif kind.startswith("web_fetch_"):
            found[t.get("name", "web_fetch")] = WebTool("fetch", t.get("max_uses"))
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


def tool_result(block: dict[str, Any]) -> dict[str, Any]:
    """The `tool_result` the model saw for a result block mirage wrote."""
    content = block["content"]
    if block["type"] == "web_search_tool_result" and isinstance(content, list):
        content = [_decode(r["encrypted_content"]) for r in content]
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

    async def run(block: dict[str, Any]) -> dict[str, Any]:
        name, tool = block["name"], tools[block["name"]]
        server_id = ID_PREFIX + block["id"]
        if tool.max_uses is not None and uses[name] >= tool.max_uses:
            error = "web_search_tool_result_error" if tool.kind == "search" else "web_fetch_tool_result_error"
            return result_block(tool, server_id, {"type": error, "error_code": "max_uses_exceeded"})
        uses[name] += 1
        counts[f"web_{tool.kind}_requests"] += 1
        args = block.get("input") or {}
        if tool.kind == "search":
            result = await world.search(str(args.get("query", "")))
        else:
            result = await world.fetch(str(args.get("url", "")))
        return result_block(tool, server_id, result)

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
        if not ours or msg.get("stop_reason") != "tool_use" or len(iterations) >= MAX_ITERATIONS:
            content += shown
            break
        results = list(await asyncio.gather(*(run(b) for b in ours)))
        content += shown + results
        if any(b.get("type") == "tool_use" and b not in ours for b in blocks):
            break  # the client has its own tools to run; ours are answered in its history
        req["messages"] = req["messages"] + [
            {"role": "assistant", "content": blocks},
            {"role": "user", "content": [tool_result(r) for r in results]},
        ]

    final = {k: v for k, v in msg.items() if k != "content"}
    return {**final, "content": content, "usage": _usage_total(iterations, counts)}
