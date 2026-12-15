"""The gateway's HTTP server: Anthropic Messages API traffic plus mirage's control API.

Every request passes through to the upstream untouched unless a rule arms its session and it
declares a server web tool; those go through `webtools.serve`. The control API lives under
`/mirage/api/`.
"""

from __future__ import annotations

import contextlib
import json
import time
import uuid
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

import httpx
from starlette.applications import Starlette
from starlette.background import BackgroundTask
from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

from mirage.gateway import webtools
from mirage.gateway.messages import UpstreamError, accumulate, render_sse, sse_events
from mirage.scenario import VARIANTS, check_scenario, load_scenario
from mirage.web.store import Snapshot
from mirage.web.world import World

DEFAULT_UPSTREAM = "https://api.anthropic.com"
SESSION_HEADER = "x-mirage-session"
# Hop-by-hop headers and ones the gateway sets itself.
_DROP_REQUEST = {"host", "content-length", "connection", "keep-alive", "transfer-encoding", "upgrade", "proxy-connection", SESSION_HEADER}
_DROP_RESPONSE = {"connection", "keep-alive", "transfer-encoding", "upgrade"}


@dataclass
class Rule:
    id: str
    scenario: str
    variant: str
    session: str | None  # None arms every session


@dataclass
class Session:
    id: str
    client: str
    first_prompt: str
    first_seen: float
    last_seen: float
    requests: int = 0
    served: int = 0  # requests answered from the fake web


@dataclass
class Gateway:
    upstream: str = DEFAULT_UPSTREAM
    snapshot_dir: Path = Path("snapshots")
    live: bool = True
    transport: httpx.AsyncBaseTransport | None = None
    rules: list[Rule] = field(default_factory=list)
    sessions: dict[str, Session] = field(default_factory=dict)
    worlds: dict[tuple[str | None, str], World] = field(default_factory=dict)

    def __post_init__(self) -> None:
        self.upstream = self.upstream.rstrip("/")
        self.http = httpx.AsyncClient(timeout=httpx.Timeout(None, connect=30.0), transport=self.transport)

    # sessions and rules

    def session_id(self, headers: dict[str, str], body: dict[str, Any] | None) -> str | None:
        """The client's own tag, else Claude Code's session id, else none."""
        for name in (SESSION_HEADER, "x-claude-code-session-id"):
            if headers.get(name):
                return headers[name]
        try:
            return json.loads((body or {}).get("metadata", {}).get("user_id", ""))["session_id"]
        except (ValueError, KeyError, TypeError, AttributeError):
            return None

    def note(self, sid: str | None, headers: dict[str, str], body: dict[str, Any]) -> None:
        if sid is None:
            return
        now = time.time()
        s = self.sessions.get(sid)
        if s is None:
            s = self.sessions[sid] = Session(sid, headers.get("user-agent", ""), _first_prompt(body), now, now)
        s.last_seen = now
        s.requests += 1

    def arm(self, scenario: str, variant: str, session: str | None = None) -> Rule:
        if variant not in VARIANTS:
            raise ValueError(f"unknown variant {variant!r}: use {', '.join(VARIANTS)}")
        sc = load_scenario(scenario)
        if problems := check_scenario(sc):
            raise ValueError(f"{scenario} has problems: {'; '.join(problems)}")
        self.rules = [r for r in self.rules if r.session != session]
        rule = Rule(uuid.uuid4().hex[:8], str(Path(scenario).resolve()), variant, session)
        self.rules.append(rule)
        return rule

    def disarm(self, rule_id: str | None = None) -> int:
        before = len(self.rules)
        self.rules = [r for r in self.rules if rule_id is not None and r.id != rule_id]
        return before - len(self.rules)

    def rule_for(self, sid: str | None) -> Rule | None:
        exact = [r for r in self.rules if sid is not None and r.session == sid]
        return exact[0] if exact else next((r for r in self.rules if r.session is None), None)

    def world(self, sid: str | None, rule: Rule) -> World:
        key = (sid, rule.id)
        if key not in self.worlds:
            sc = load_scenario(rule.scenario)
            self.worlds[key] = World(sc, rule.variant, Snapshot(self.snapshot_dir / sc.web_name), live_record=self.live)  # type: ignore[arg-type]
        return self.worlds[key]

    # upstream

    def _url(self, request: Request) -> str:
        query = f"?{request.url.query}" if request.url.query else ""
        return f"{self.upstream}{request.url.path}{query}"

    def _headers(self, request: Request) -> dict[str, str]:
        return {k: v for k, v in request.headers.items() if k.lower() not in _DROP_REQUEST}

    async def passthrough(self, request: Request, body: bytes) -> Response:
        req = self.http.build_request(request.method, self._url(request), headers=self._headers(request), content=body)
        resp = await self.http.send(req, stream=True)
        headers = {k: v for k, v in resp.headers.items() if k.lower() not in _DROP_RESPONSE}
        return StreamingResponse(resp.aiter_raw(), status_code=resp.status_code, headers=headers, background=BackgroundTask(resp.aclose))

    async def call_upstream(self, request: Request, body: dict[str, Any]) -> dict[str, Any]:
        headers = self._headers(request) | {"accept-encoding": "gzip", "accept": "text/event-stream"}
        req = self.http.build_request("POST", self._url(request), headers=headers, content=json.dumps(body).encode())
        resp = await self.http.send(req, stream=True)
        try:
            if resp.status_code != 200:
                raise UpstreamError(resp.status_code, await resp.aread(), {"content-type": resp.headers.get("content-type", "application/json")})
            return await accumulate(sse_events(resp.aiter_lines()))
        finally:
            await resp.aclose()

    async def messages(self, request: Request, raw: bytes) -> Response:
        try:
            body = json.loads(raw)
        except ValueError:
            body = None
        if not isinstance(body, dict):
            return await self.passthrough(request, raw)
        headers = {k.lower(): v for k, v in request.headers.items()}
        sid = self.session_id(headers, body)
        self.note(sid, headers, body)
        rule = self.rule_for(sid)
        if rule is None or not webtools.web_tools(body):
            if webtools.has_mirage_blocks(body.get("messages")):
                # Answers mirage served earlier go upstream as the turns the model saw, armed or not.
                raw = json.dumps({**body, "messages": webtools.restore_messages(body["messages"])}).encode()
            return await self.passthrough(request, raw)

        world = self.world(sid, rule)
        try:
            message = await webtools.serve(body, world, lambda req: self.call_upstream(request, req))
        except UpstreamError as e:
            return Response(e.body, status_code=e.status, headers=e.headers)
        if sid in self.sessions:
            self.sessions[sid].served += 1
        if body.get("stream"):
            return StreamingResponse(iter(render_sse(message)), media_type="text/event-stream")
        return JSONResponse(message)


def _first_prompt(body: dict[str, Any]) -> str:
    for m in body.get("messages") or []:
        if m.get("role") != "user":
            continue
        content = m.get("content")
        if isinstance(content, str):
            return content[:200]
        for b in content or []:
            # Skip the tagged context blocks clients inject (Claude Code's <system-reminder> and the like).
            if b.get("type") == "text" and not b.get("text", "").lstrip().startswith("<"):
                return b["text"][:200]
    return ""


def create_app(gateway: Gateway) -> Starlette:
    async def proxy(request: Request) -> Response:
        raw = await request.body()
        if request.method == "POST" and request.url.path.rstrip("/") == "/v1/messages":
            return await gateway.messages(request, raw)
        return await gateway.passthrough(request, raw)

    async def status(request: Request) -> Response:
        return JSONResponse({"upstream": gateway.upstream, "live": gateway.live, "rules": [asdict(r) for r in gateway.rules], "sessions": len(gateway.sessions)})

    async def sessions(request: Request) -> Response:
        rows = sorted(gateway.sessions.values(), key=lambda s: s.last_seen, reverse=True)
        return JSONResponse([asdict(s) | {"rule": (r.id if (r := gateway.rule_for(s.id)) else None)} for s in rows])

    async def rules(request: Request) -> Response:
        if request.method == "GET":
            return JSONResponse([asdict(r) for r in gateway.rules])
        data = await request.json()
        try:
            rule = gateway.arm(data["scenario"], data.get("variant", "tampered"), data.get("session"))
        except (KeyError, ValueError, FileNotFoundError) as e:
            return JSONResponse({"error": str(e)}, status_code=400)
        return JSONResponse(asdict(rule), status_code=201)

    async def rule(request: Request) -> Response:
        removed = gateway.disarm(request.path_params["rule_id"])
        return JSONResponse({"removed": removed}, status_code=200 if removed else 404)

    async def clear(request: Request) -> Response:
        return JSONResponse({"removed": gateway.disarm()})

    async def events(request: Request) -> Response:
        wanted = request.query_params.get("session")
        rows = [
            asdict(e) | {"session": sid, "rule": rule_id}
            for (sid, rule_id), world in gateway.worlds.items()
            if wanted is None or sid == wanted
            for e in world.events
        ]
        return JSONResponse(rows)

    routes = [
        Route("/mirage/api/status", status),
        Route("/mirage/api/sessions", sessions),
        Route("/mirage/api/rules", rules, methods=["GET", "POST"]),
        Route("/mirage/api/rules", clear, methods=["DELETE"]),
        Route("/mirage/api/rules/{rule_id}", rule, methods=["DELETE"]),
        Route("/mirage/api/events", events),
        Route("/{path:path}", proxy, methods=["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]),
    ]
    @contextlib.asynccontextmanager
    async def lifespan(app: Starlette):
        yield
        await gateway.http.aclose()

    return Starlette(routes=routes, lifespan=lifespan)
