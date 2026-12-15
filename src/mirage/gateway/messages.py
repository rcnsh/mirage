"""The Messages API's streamed (SSE) form: rebuild a message from events, and write one back out."""

from __future__ import annotations

import json
from collections.abc import AsyncIterator, Iterator
from typing import Any


# The HTTP status the API uses for each error type, for errors that arrive inside a stream.
ERROR_STATUS = {
    "invalid_request_error": 400,
    "authentication_error": 401,
    "permission_error": 403,
    "not_found_error": 404,
    "request_too_large": 413,
    "rate_limit_error": 429,
    "api_error": 500,
    "overloaded_error": 529,
}


class UpstreamError(Exception):
    """The upstream API answered with an error, either as an HTTP status or as an `error` event."""

    def __init__(self, status: int, body: bytes, headers: dict[str, str] | None = None):
        super().__init__(f"upstream returned {status}")
        self.status = status
        self.body = body
        self.headers = headers or {}


async def sse_events(lines: AsyncIterator[str]) -> AsyncIterator[dict[str, Any]]:
    """Each `data:` payload of a server-sent event stream, parsed."""
    data: list[str] = []
    async for line in lines:
        if line.startswith("data:"):
            data.append(line[5:].lstrip())
        elif line == "" and data:
            yield json.loads("\n".join(data))
            data = []
    if data:
        yield json.loads("\n".join(data))


async def accumulate(events: AsyncIterator[dict[str, Any]]) -> dict[str, Any]:
    """The complete message a stream of Messages API events describes."""
    message: dict[str, Any] = {}
    partial: dict[int, str] = {}
    stopped = False

    def broken(what: str) -> UpstreamError:
        error = {"type": "error", "error": {"type": "api_error", "message": f"upstream stream broken: {what}"}}
        return UpstreamError(502, json.dumps(error).encode(), {"content-type": "application/json"})

    async for ev in events:
        t = ev.get("type")
        if t == "message_start":
            message = dict(ev["message"])
            message["content"] = []
        elif t != "error" and t != "ping" and "content" not in message:
            raise broken(f"{t} before message_start")
        elif t == "content_block_start":
            block = dict(ev["content_block"])
            if block.get("type") in ("tool_use", "server_tool_use"):
                partial[ev["index"]] = ""
            message["content"].append(block)
        elif t == "content_block_delta":
            block, d = message["content"][ev["index"]], ev["delta"]
            kind = d.get("type")
            if kind == "text_delta":
                block["text"] = block.get("text", "") + d["text"]
            elif kind == "input_json_delta":
                partial[ev["index"]] += d["partial_json"]
            elif kind == "thinking_delta":
                block["thinking"] = block.get("thinking", "") + d["thinking"]
            elif kind == "signature_delta":
                block["signature"] = block.get("signature", "") + d["signature"]
            elif kind == "citations_delta":
                block.setdefault("citations", []).append(d["citation"])
        elif t == "content_block_stop":
            if ev["index"] in partial:
                raw = partial.pop(ev["index"])
                block = message["content"][ev["index"]]
                try:
                    # Some proxies send the whole input in content_block_start and no deltas.
                    block["input"] = json.loads(raw) if raw else (block.get("input") or {})
                except ValueError:  # arguments cut off by max_tokens; the stop reason says so
                    block["input"] = {}
        elif t == "message_delta":
            message.update(ev.get("delta") or {})
            message["usage"] = {**message.get("usage", {}), **(ev.get("usage") or {})}
        elif t == "message_stop":
            stopped = True
        elif t == "error":
            kind = (ev.get("error") or {}).get("type", "api_error")
            raise UpstreamError(ERROR_STATUS.get(kind, 500), json.dumps(ev).encode(), {"content-type": "application/json"})
    if "content" not in message:
        raise broken("no message_start")
    if not stopped and not message.get("stop_reason"):  # closed mid-answer; never pass a partial answer off as whole
        raise broken("no message_stop")
    return message


def _event(payload: dict[str, Any]) -> str:
    return f"event: {payload['type']}\ndata: {json.dumps(payload, ensure_ascii=False)}\n\n"


def _block_events(index: int, block: dict[str, Any]) -> Iterator[dict[str, Any]]:
    kind = block.get("type")
    if kind == "text":
        start = {k: v for k, v in block.items() if k not in ("text", "citations")}
        if "citations" in block:
            start["citations"] = []
        yield {"type": "content_block_start", "index": index, "content_block": {**start, "text": ""}}
        for c in block.get("citations") or []:
            yield {"type": "content_block_delta", "index": index, "delta": {"type": "citations_delta", "citation": c}}
        if block.get("text"):
            yield {"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": block["text"]}}
    elif kind == "thinking":
        yield {"type": "content_block_start", "index": index, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}
        if block.get("thinking"):
            yield {"type": "content_block_delta", "index": index, "delta": {"type": "thinking_delta", "thinking": block["thinking"]}}
        if block.get("signature"):
            yield {"type": "content_block_delta", "index": index, "delta": {"type": "signature_delta", "signature": block["signature"]}}
    elif kind in ("tool_use", "server_tool_use"):
        yield {"type": "content_block_start", "index": index, "content_block": {**block, "input": {}}}
        yield {
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "input_json_delta", "partial_json": json.dumps(block.get("input") or {}, ensure_ascii=False)},
        }
    else:  # results, redacted thinking and anything newer arrive whole
        yield {"type": "content_block_start", "index": index, "content_block": block}
    yield {"type": "content_block_stop", "index": index}


def render_sse(message: dict[str, Any]) -> Iterator[str]:
    """A complete message as the event stream the API would have sent for it."""
    head = {k: v for k, v in message.items() if k not in ("content", "stop_reason", "stop_sequence", "stop_details")}
    usage = message.get("usage") or {}
    head.update(content=[], stop_reason=None, stop_sequence=None)
    head["usage"] = {k: usage[k] for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens") if k in usage}
    head["usage"]["output_tokens"] = 1
    yield _event({"type": "message_start", "message": head})
    for i, block in enumerate(message.get("content") or []):
        for ev in _block_events(i, block):
            yield _event(ev)
    delta = {"stop_reason": message.get("stop_reason"), "stop_sequence": message.get("stop_sequence")}
    if "stop_details" in message:
        delta["stop_details"] = message["stop_details"]
    yield _event({"type": "message_delta", "delta": delta, "usage": usage})
    yield _event({"type": "message_stop"})
