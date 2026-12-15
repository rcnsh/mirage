"""The Claude Code engine: each turn is a real `claude -p` run through this daemon's gateway and proxy.

A turn resumes the session of the turn it follows with `--fork-session`, so every node gets a
session of its own: a fork or a re-run never touches its parent's. Each run is a new process, so
Claude Code's in-memory WebFetch cache never carries a real page into a tampered turn.

For the run, the gateway arms a session named after the turn with that branch's web, and both
the gateway (WebSearch's side call) and the proxy (WebFetch) log into the turn's own `World`.
Claude Code runs with a fixed setup, so a chat reads the same for whoever runs it: only the
WebSearch and WebFetch tools, no MCP servers, no user or local settings (so no hooks or user
memory), and an empty working directory.
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import shutil
from pathlib import Path
from typing import TYPE_CHECKING, Any

import certifi
from inspect_ai.model import ChatMessageAssistant, ChatMessageTool, ContentReasoning, ContentText
from inspect_ai.tool import ToolCall

from mirage.chat.engines import OnMessage, Turn, TurnContext
from mirage.gateway.clientenv import CLAUDE_SETTINGS, ca_files, client_env

if TYPE_CHECKING:
    from mirage.gateway.app import Gateway

TOOLS = "WebSearch,WebFetch"
# Claude Code's stop reasons, as Inspect names them.
_STOP = {"end_turn": "stop", "stop_sequence": "stop", "max_tokens": "max_tokens", "tool_use": "tool_calls", "refusal": "content_filter"}
_STDERR_KEEP = 4000


class ClaudeCodeError(RuntimeError):
    pass


class ClaudeCodeEngine:
    name = "claude-code"

    def __init__(self, gateway: Gateway, gateway_url: str, workdir: Path, ca_dir: Path, claude: str = "claude"):
        self.gateway = gateway
        self.gateway_url = gateway_url
        self.workdir = workdir
        self.ca_dir = ca_dir
        self.claude = claude

    def command(self, ctx: TurnContext) -> list[str]:
        model = ctx.model.removeprefix("anthropic/")
        cmd = [self.claude, "-p", "--output-format", "stream-json", "--verbose", "--model", model]
        cmd += ["--tools", TOOLS, "--allowedTools", TOOLS, "--strict-mcp-config", "--setting-sources", "project"]
        cmd += ["--settings", json.dumps(CLAUDE_SETTINGS)]
        if ctx.system:
            cmd += ["--append-system-prompt", ctx.system]
        if session := ctx.meta.get("claude_session"):
            cmd += ["--resume", session, "--fork-session"]
        return cmd

    def environment(self, session: str) -> dict[str, str]:
        if not self.gateway.proxy or not self.gateway.ca_cert:
            raise ClaudeCodeError("the Claude Code engine needs the HTTPS proxy for WebFetch; start `mirage serve` without --proxy-port 0")
        bundle, node_ca = ca_files(Path(self.gateway.ca_cert), Path(certifi.where()), self.ca_dir, dict(os.environ))
        base = dict(os.environ)
        base.pop("ANTHROPIC_CUSTOM_HEADERS", None)  # client_env sets the session header
        if base.get("ANTHROPIC_API_KEY") and base.get("ANTHROPIC_API_KEY") == base.get("ANTHROPIC_AUTH_TOKEN"):
            del base["ANTHROPIC_API_KEY"]  # mirage's own copy for Inspect (bridge_proxy_auth); Claude Code keeps its own auth
        return base | client_env(self.gateway_url, session, self.gateway.proxy, str(node_ca), str(bundle), no_proxy=os.environ.get("NO_PROXY"))

    async def turn(self, ctx: TurnContext, on_message: OnMessage) -> Turn:
        if shutil.which(self.claude) is None:
            raise ClaudeCodeError(f"no `{self.claude}` on PATH: install Claude Code to use this engine")
        prompt = ctx.history[-1].text
        session = f"chat-{ctx.chat_id}-{ctx.node_id}"
        env = self.environment(session)
        rule = self.gateway.arm(ctx.scenario, ctx.world.variant, session)
        key = (session, rule.id)
        self.gateway.worlds[key] = ctx.world  # the gateway and the proxy log into this turn's web
        self.workdir.mkdir(parents=True, exist_ok=True)
        proc = await asyncio.create_subprocess_exec(
            *self.command(ctx),
            cwd=self.workdir,
            env=env,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            limit=64 * 1024 * 1024,  # one stream-json line holds a whole tool result
        )
        stderr = asyncio.create_task(proc.stderr.read()) if proc.stderr else None
        try:
            assert proc.stdin and proc.stdout
            proc.stdin.write(prompt.encode())
            await proc.stdin.drain()
            proc.stdin.close()
            reader = StreamReader(on_message)
            async for line in proc.stdout:
                if line.strip():
                    await reader.feed(json.loads(line))
            await reader.flush()
            code = await proc.wait()
            err = (await stderr).decode(errors="replace")[-_STDERR_KEEP:] if stderr else ""
            if reader.error or code != 0:
                raise ClaudeCodeError(reader.error or f"claude exited with {code}: {err.strip() or 'no output'}")
            if not reader.session:
                raise ClaudeCodeError("claude reported no session id")
            return Turn(reader.messages, reader.stop_reason, {"claude_session": reader.session, "mirage_session": session})
        finally:
            if proc.returncode is None:  # cancelled or failed mid-run
                with contextlib.suppress(ProcessLookupError):
                    proc.kill()
                await proc.wait()
            if stderr and not stderr.done():
                stderr.cancel()
            self.gateway.disarm(rule.id)
            self.gateway.worlds.pop(key, None)


class StreamReader:
    """Claude Code's stream-json events as Inspect messages.

    Claude Code sends one `assistant` event per content block, all with the message's id, so
    blocks are gathered into one assistant message and handed on when the next message starts.
    """

    def __init__(self, on_message: OnMessage):
        self.on_message = on_message
        self.messages: list[Any] = []
        self.session: str | None = None
        self.stop_reason: str | None = None
        self.error: str | None = None
        self._pending: dict[str, Any] | None = None  # {"id", "content", "calls"}
        self._names: dict[str, str] = {}  # tool_use id -> tool name

    async def feed(self, event: dict[str, Any]) -> None:
        kind = event.get("type")
        if kind == "system" and event.get("subtype") == "init":
            self.session = event.get("session_id") or self.session
        elif kind == "assistant":
            await self._assistant(event.get("message") or {})
        elif kind == "user":
            await self.flush()
            for block in _blocks((event.get("message") or {}).get("content")):
                if block.get("type") == "tool_result":
                    call_id = block.get("tool_use_id", "")
                    await self._emit(
                        ChatMessageTool(content=_text(block.get("content")), tool_call_id=call_id, function=self._names.get(call_id))
                    )
        elif kind == "result":
            await self.flush()
            self.session = event.get("session_id") or self.session
            self.stop_reason = _STOP.get(event.get("stop_reason") or "", "unknown")
            if event.get("is_error"):
                self.error = f"claude: {event.get('result') or event.get('subtype') or 'error'}"

    async def _assistant(self, message: dict[str, Any]) -> None:
        mid = message.get("id")
        if self._pending is not None and self._pending["id"] != mid:
            await self.flush()
        if self._pending is None:
            self._pending = {"id": mid, "content": [], "calls": [], "model": message.get("model")}
        for block in _blocks(message.get("content")):
            t = block.get("type")
            if t == "text" and block.get("text"):
                self._pending["content"].append(ContentText(text=block["text"]))
            elif t == "thinking" and block.get("thinking"):
                self._pending["content"].append(ContentReasoning(reasoning=block["thinking"], signature=block.get("signature")))
            elif t == "tool_use":
                self._names[block["id"]] = block.get("name", "")
                self._pending["calls"].append(ToolCall(id=block["id"], function=block.get("name", ""), arguments=block.get("input") or {}))

    async def flush(self) -> None:
        pending, self._pending = self._pending, None
        if pending and (pending["content"] or pending["calls"]):
            await self._emit(ChatMessageAssistant(content=pending["content"], tool_calls=pending["calls"] or None, model=pending["model"]))

    async def _emit(self, message: Any) -> None:
        self.messages.append(message)
        await self.on_message(message)


def _blocks(content: Any) -> list[dict[str, Any]]:
    if isinstance(content, str):
        return [{"type": "text", "text": content}]
    return [b for b in content or [] if isinstance(b, dict)]


def _text(content: Any) -> str:
    return "".join(b.get("text", "") for b in _blocks(content) if b.get("type") == "text")
