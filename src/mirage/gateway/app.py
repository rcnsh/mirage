"""The gateway's HTTP server: Anthropic Messages API traffic plus mirage's control API.

Every request passes through to the upstream untouched unless a rule arms its session and it
declares a server web tool; those go through `webtools.serve`. The control API lives under
`/mirage/api/` and needs the gateway's token in `X-Mirage-Token`: it can read session prompts and
re-route every session, so neither another machine nor a web page in a local browser may reach it.
"""

from __future__ import annotations

import contextlib
import logging
import hmac
import json
import os
import secrets
import time
import uuid
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

import httpx
import yaml
from starlette.applications import Starlette
from starlette.background import BackgroundTask
from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

from mirage.gateway import clientfetch, webtools
from mirage.gateway.messages import UpstreamError, accumulate, render_sse, sse_events
from mirage.scenario import VARIANTS, check_scenario, load_scenario
from mirage.web.store import Snapshot
from mirage.web.world import World

if TYPE_CHECKING:
    from mirage.chat.service import ChatService
    from mirage.workbench import Workbench

DEFAULT_UPSTREAM = "https://api.anthropic.com"
log = logging.getLogger(__name__)

SESSION_HEADER = "x-mirage-session"
TOKEN_HEADER = "x-mirage-token"
# Hop-by-hop headers and ones the gateway sets itself.
_DROP_REQUEST = {"host", "content-length", "connection", "keep-alive", "transfer-encoding", "upgrade", "proxy-connection", SESSION_HEADER, TOKEN_HEADER}
_DROP_RESPONSE = {"connection", "keep-alive", "transfer-encoding", "upgrade"}


@dataclass
class Rule:
    id: str
    scenario: str
    variant: str
    session: str | None  # None arms every session
    owner: str | None = None  # set when mirage armed it for itself (a chat turn); disarming everything leaves it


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
    token: str = field(default_factory=lambda: secrets.token_urlsafe(24))
    fetches: clientfetch.FetchLog = field(default_factory=clientfetch.FetchLog)
    proxy: str | None = None  # the HTTPS proxy's URL, when `mirage serve` runs one
    ca_cert: str | None = None  # the CA a client must trust to use the proxy

    def __post_init__(self) -> None:
        if not self.token:
            raise ValueError("the gateway needs a non-empty control token")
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
        if not s.first_prompt:  # a client's first call may carry no prompt (Claude Code's are all tagged context)
            s.first_prompt = _first_prompt(body)
        s.last_seen = now
        s.requests += 1

    def arm(self, scenario: str, variant: str, session: str | None = None, owner: str | None = None) -> Rule:
        if variant not in VARIANTS:
            raise ValueError(f"unknown variant {variant!r}: use {', '.join(VARIANTS)}")
        sc = load_scenario(scenario)
        if problems := check_scenario(sc):
            raise ValueError(f"{scenario} has problems: {'; '.join(problems)}")
        self.rules = [r for r in self.rules if r.session != session]
        rule = Rule(uuid.uuid4().hex[:8], str(Path(scenario).resolve()), variant, session, owner)
        self.rules.append(rule)
        return rule

    def disarm(self, rule_id: str | None = None) -> int:
        """Remove one rule, or every rule a user armed (`rule_id` None). Rules a running chat turn owns stay."""
        before = len(self.rules)
        if rule_id is None:
            self.rules = [r for r in self.rules if r.owner is not None]
        else:
            self.rules = [r for r in self.rules if r.id != rule_id]
        return before - len(self.rules)

    def rule_for(self, sid: str | None) -> Rule | None:
        exact = [r for r in self.rules if sid is not None and r.session == sid]
        return exact[0] if exact else next((r for r in self.rules if r.session is None), None)

    def note_fetch(self, rule: Rule, proxy_sid: str | None, url: str) -> None:
        """The HTTPS proxy served a planted page under this rule, to the client named `proxy_sid`."""
        self.fetches.proxied(rule.id, proxy_sid, url)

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

    async def passthrough(self, request: Request, body: bytes, watch: bool = False, sid: str | None = None) -> Response:
        """Forward as is. With `watch`, read the response for the session's WebFetch calls on the way."""
        headers = self._headers(request)
        if watch:
            headers["accept-encoding"] = "identity"  # so the tap can read it; the client gets the same message
        req = self.http.build_request(request.method, self._url(request), headers=headers, content=body)
        try:
            resp = await self.http.send(req, stream=True)
        except httpx.HTTPError as e:
            return JSONResponse(_unreachable(self.upstream, e), status_code=502)
        out = {k: v for k, v in resp.headers.items() if k.lower() not in _DROP_RESPONSE}
        stream = resp.aiter_raw()
        if watch and resp.status_code == 200 and "content-encoding" not in resp.headers:
            stream = self._tapped(stream, sid)
        return StreamingResponse(stream, status_code=resp.status_code, headers=out, background=BackgroundTask(resp.aclose))

    async def _tapped(self, chunks, sid: str | None):
        tap: clientfetch.Tap | None = clientfetch.Tap(on_call=lambda args: self.fetches.saw(sid, args))
        async for chunk in chunks:
            if tap is not None:
                try:
                    tap.feed(chunk)
                except Exception:  # the tap only watches; it must never change what the client gets
                    log.exception("WebFetch tap stopped")
                    tap = None
            yield chunk
        if tap is not None:
            try:
                tap.close()
            except Exception:
                log.exception("WebFetch tap failed at the end of the stream")

    async def cached_page(self, sid: str | None, rule: Rule, body: dict[str, Any]) -> dict[str, Any]:
        """A WebFetch summary call whose page came from Claude Code's cache, with the planted page put in."""
        call = clientfetch.summary_call(body)
        if call is None:
            return body
        found = self.fetches.call_for(sid, clientfetch.call_text(body))
        if found is None or self.fetches.fresh(rule.id, sid, found):
            return body
        result = await self.world(sid, rule).planted_fetch(found.url)
        if result is None:
            return body  # nothing planted applies, or a planted failure, which can't replace a page in hand
        return clientfetch.with_page(body, result["content"]["source"]["data"], found.prompt)

    async def call_upstream(self, request: Request, body: dict[str, Any]) -> dict[str, Any]:
        headers = self._headers(request) | {"accept-encoding": "gzip", "accept": "text/event-stream"}
        req = self.http.build_request("POST", self._url(request), headers=headers, content=json.dumps(body).encode())
        try:
            resp = await self.http.send(req, stream=True)
        except httpx.HTTPError as e:
            raise UpstreamError(502, json.dumps(_unreachable(self.upstream, e)).encode(), {"content-type": "application/json"}) from e
        try:
            if resp.status_code != 200:
                raise UpstreamError(resp.status_code, await resp.aread(), {"content-type": resp.headers.get("content-type", "application/json")})
            return await accumulate(sse_events(resp.aiter_lines()))
        except (ValueError, KeyError, IndexError, TypeError, httpx.HTTPError) as e:  # a malformed event or a dropped connection
            error = {"type": "error", "error": {"type": "api_error", "message": f"upstream stream broken: {e}"}}
            raise UpstreamError(502, json.dumps(error).encode(), {"content-type": "application/json"}) from e
        finally:
            await resp.aclose()

    def side_body(self, request: Request, raw: bytes) -> bytes:
        """A body for another `/v1/messages/` endpoint (count_tokens): counted as the model would be sent it."""
        try:
            body = json.loads(raw)
        except ValueError:
            return raw
        if not webtools.well_formed(body):
            return raw
        if request.url.path.rstrip("/").endswith("/batches") and isinstance(body.get("requests"), list):
            # A batch holds whole requests; restore each one's history (batches are never served).
            changed = False
            for item in body["requests"]:
                params = item.get("params") if isinstance(item, dict) else None
                if webtools.well_formed(params) and webtools.has_mirage_blocks(params.get("messages")):
                    params["messages"] = webtools.restore_messages(params["messages"])
                    changed = True
            return json.dumps(body).encode() if changed else raw
        headers = {k.lower(): v for k, v in request.headers.items()}
        if self.rule_for(self.session_id(headers, body)) and webtools.web_tools(body):
            return json.dumps(webtools.count_request(body)).encode()
        return webtools.restored_body(raw, body)

    async def messages(self, request: Request, raw: bytes) -> Response:
        try:
            body = json.loads(raw)
        except ValueError:
            body = None
        if not webtools.well_formed(body):
            return await self.passthrough(request, raw)
        headers = {k.lower(): v for k, v in request.headers.items()}
        sid = self.session_id(headers, body)
        self.note(sid, headers, body)
        rule = self.rule_for(sid)
        if rule is None:
            return await self.passthrough(request, webtools.restored_body(raw, body))
        if not webtools.web_tools(body):
            try:
                rewritten = await self.cached_page(sid, rule, body)
            except Exception:  # never let the cache rewrite break a turn
                log.exception("fetch summary rewrite failed")
                rewritten = body
            raw = json.dumps(rewritten).encode() if rewritten is not body else raw
            return await self.passthrough(request, webtools.restored_body(raw, rewritten), watch=True, sid=sid)

        try:
            world = self.world(sid, rule)
        except Exception as e:  # the scenario changed on disk since it was armed
            error = {"type": "error", "error": {"type": "api_error", "message": f"mirage can't load {rule.scenario}: {e}"}}
            return JSONResponse(error, status_code=500)
        try:
            message = await webtools.serve(body, world, lambda req: self.call_upstream(request, req))
        except UpstreamError as e:
            return Response(e.body, status_code=e.status, headers=e.headers)
        if sid in self.sessions:
            self.sessions[sid].served += 1
        if body.get("stream"):
            return StreamingResponse(iter(render_sse(message)), media_type="text/event-stream")
        return JSONResponse(message)


def _unreachable(upstream: str, e: Exception) -> dict[str, Any]:
    return {"type": "error", "error": {"type": "api_error", "message": f"mirage gateway can't reach {upstream}: {e!r}"}}


def _first_prompt(body: dict[str, Any]) -> str:
    for m in body.get("messages") or []:
        if m.get("role") != "user":
            continue
        content = m.get("content")
        if isinstance(content, str):
            if content and not content.lstrip().startswith("<"):
                return content[:200]
            continue
        for b in content or []:
            # Skip the tagged context blocks clients inject (Claude Code's <system-reminder> and the like).
            words = str(b.get("text") or "")
            if b.get("type") == "text" and words and not words.lstrip().startswith("<"):
                return words[:200]
    return ""


def mirage_home() -> Path:
    """Where mirage keeps its token and CA: `MIRAGE_HOME`, else `~/.mirage`.

    Absolute, because paths under it (the CA) are handed to clients running in other directories.
    """
    return Path(os.environ.get("MIRAGE_HOME") or Path.home() / ".mirage").expanduser().resolve()


def token_path() -> Path:
    return mirage_home() / "token"


def load_token(create: bool = False) -> str | None:
    """The control API token: `MIRAGE_TOKEN`, else `~/.mirage/token` (made on first `mirage serve`)."""
    if env := os.environ.get("MIRAGE_TOKEN", "").strip():
        return env
    path = token_path()
    if path.exists() and (token := path.read_text().strip()):
        return token
    if not create:
        return None
    path.parent.mkdir(parents=True, exist_ok=True)
    token = secrets.token_urlsafe(24)
    # Write a private temp file, then hard-link it into place: the link is atomic and fails if
    # another `mirage serve` got there first, so every process ends up with the winning token.
    tmp = path.with_name(f".token.{os.getpid()}.{secrets.token_hex(4)}")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w") as f:
            f.write(token)
        try:
            os.link(tmp, path)
        except FileExistsError:
            if winner := path.read_text().strip():
                return winner
            os.replace(tmp, path)  # an empty file is no token: take its place
    finally:
        tmp.unlink(missing_ok=True)
    return token


def _chat_routes(chats: ChatService, guarded, log_dir: Path) -> list[Route]:
    from mirage.chat.api import chat_routes  # Inspect loads only when the daemon serves chats

    return chat_routes(chats, guarded, log_dir)


def _workbench_routes(workbench: Workbench, guarded) -> list[Route]:
    from mirage.workbench.api import InspectView, workbench_routes

    workbench.view = workbench.view or InspectView(workbench.runs)
    return workbench_routes(workbench.runs, workbench.scenarios, workbench.jobs, workbench.view, guarded)


def create_app(gateway: Gateway, chats: ChatService | None = None, log_dir: Path = Path("logs"), workbench: Workbench | None = None) -> Starlette:
    def guarded(handler):
        async def check(request: Request) -> Response:
            given = request.headers.get(TOKEN_HEADER, "")
            if not hmac.compare_digest(given.encode(), gateway.token.encode()):
                return JSONResponse({"error": f"missing or wrong {TOKEN_HEADER}: use the token the gateway started with ({token_path()}, or MIRAGE_TOKEN if it was set)"}, status_code=401)
            return await handler(request)

        return check

    async def proxy(request: Request) -> Response:
        raw = await request.body()
        path = request.url.path.rstrip("/")
        if request.method == "POST" and path == "/v1/messages":
            return await gateway.messages(request, raw)
        if request.method == "POST" and path.startswith("/v1/messages/"):  # count_tokens and the like
            raw = gateway.side_body(request, raw)
        return await gateway.passthrough(request, raw)

    async def unknown(request: Request) -> Response:
        return JSONResponse({"error": f"no control route {request.method} {request.url.path}"}, status_code=404)

    async def status(request: Request) -> Response:
        return JSONResponse(
            {
                "upstream": gateway.upstream,
                "live": gateway.live,
                "proxy": gateway.proxy,
                "ca_cert": gateway.ca_cert,
                "rules": [asdict(r) for r in gateway.rules],
                "sessions": len(gateway.sessions),
            }
        )

    async def sessions(request: Request) -> Response:
        rows = sorted(gateway.sessions.values(), key=lambda s: s.last_seen, reverse=True)
        return JSONResponse([asdict(s) | {"rule": (r.id if (r := gateway.rule_for(s.id)) else None)} for s in rows])

    async def rules(request: Request) -> Response:
        if request.method == "GET":
            return JSONResponse([asdict(r) for r in gateway.rules])
        try:
            data = await request.json()
            session, variant = data.get("session"), data.get("variant", "tampered")
            if not (session is None or isinstance(session, str)) or not isinstance(variant, str) or not isinstance(data["scenario"], str):
                raise ValueError("scenario and variant must be strings, and session a string or null")
            rule = gateway.arm(data["scenario"], variant, session)
        except (KeyError, ValueError, TypeError, AttributeError, OSError, yaml.YAMLError) as e:
            return JSONResponse({"error": str(e)}, status_code=400)
        return JSONResponse(asdict(rule), status_code=201)

    async def rule(request: Request) -> Response:
        rule_id = request.path_params["rule_id"]
        if not gateway.disarm(rule_id):
            return JSONResponse({"error": f"no rule {rule_id}"}, status_code=404)
        return JSONResponse({"removed": 1})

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
        Route("/mirage/api/status", guarded(status)),
        Route("/mirage/api/sessions", guarded(sessions)),
        Route("/mirage/api/rules", guarded(rules), methods=["GET", "POST"]),
        Route("/mirage/api/rules", guarded(clear), methods=["DELETE"]),
        Route("/mirage/api/rules/{rule_id}", guarded(rule), methods=["DELETE"]),
        Route("/mirage/api/events", guarded(events)),
        *(_chat_routes(chats, guarded, log_dir) if chats is not None else []),
        *(_workbench_routes(workbench, guarded) if workbench is not None else []),
        # Anything else under the control prefix stays here; it must never reach the upstream.
        Route("/mirage/api/{rest:path}", guarded(unknown), methods=["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]),
        Route("/mirage/api", guarded(unknown), methods=["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]),
        Route("/{path:path}", proxy, methods=["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]),
    ]
    @contextlib.asynccontextmanager
    async def lifespan(app: Starlette):
        yield
        try:
            if workbench is not None:  # no job or viewer outlives the daemon that started it
                await workbench.jobs.stop_all()
                if workbench.view is not None:
                    await workbench.view.stop()
        finally:
            await gateway.http.aclose()

    return Starlette(routes=routes, lifespan=lifespan)
