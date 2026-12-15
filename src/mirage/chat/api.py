"""Chat routes of the daemon's control API, under `/mirage/api/chats` (token-guarded like the rest).

    GET    /chats                              summaries, newest first
    POST   /chats                              {scenario, model, engine?, system?, title?, web?}
    GET    /chats/{id}                         the whole tree, plus the scenario's prompt as a draft
    PATCH  /chats/{id}                         {title}: rename; an empty title falls back to the first message
    DELETE /chats/{id}
    POST   /chats/{id}/send                    {parents: [node id | null], text, webs?}
    POST   /chats/{id}/nodes/{node}/regenerate
    POST   /chats/{id}/nodes/{node}/cancel
    GET    /chats/{id}/stream                  SSE: `chat` once, then `node` on every change
    POST   /chats/{id}/export                  {judge?, leaves?}: an Inspect log, judged if `judge` is set
"""

from __future__ import annotations

import json
from collections.abc import AsyncIterator, Callable
from pathlib import Path
from typing import Any

import yaml
from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

from mirage.chat.export import export_chat
from mirage.chat.service import ChatError, ChatService
from mirage.chat.tree import Chat
from mirage.models import model_name

PING = 15.0  # seconds between keep-alive comments on an idle stream


def _sse(event: str, data: Any) -> bytes:
    return f"event: {event}\ndata: {json.dumps(data, ensure_ascii=False)}\n\n".encode()


def chat_routes(service: ChatService, guarded: Callable, log_dir: Path) -> list[Route]:
    def error(e: Exception, status: int = 400) -> Response:
        return JSONResponse({"error": str(e)}, status_code=status)

    def view(chat: Chat) -> dict[str, Any]:
        try:
            prompt = service.scenario(chat.scenario).prompt
        except (OSError, ValueError, yaml.YAMLError):
            prompt = None  # the scenario folder moved or broke; the chat itself is still readable
        return chat.to_json() | {"prompt": prompt}

    async def body(request: Request) -> dict[str, Any]:
        data = await request.json()
        if not isinstance(data, dict):
            raise ValueError("the body must be a JSON object")
        return data

    def strings(data: dict[str, Any], *keys: str, required: tuple[str, ...] = ()) -> None:
        for k in required:
            if not isinstance(data.get(k), str) or not data[k].strip():
                raise ValueError(f"{k} is required, as a non-empty string")
        for k in keys:
            if k in data and data[k] is not None and not isinstance(data[k], str):
                raise ValueError(f"{k} must be a string")

    def with_chat(handler):
        async def run(request: Request) -> Response:
            try:
                chat = service.chat(request.path_params["chat_id"])
            except KeyError:
                return error(KeyError(f"no chat {request.path_params['chat_id']}"), 404)
            except (ValueError, TypeError) as e:  # a chat file this version can't read
                return error(ValueError(f"chat {request.path_params['chat_id']} can't be read: {e}"), 500)
            try:
                return await handler(request, chat)
            except (ChatError, ValueError, TypeError, KeyError, OSError, yaml.YAMLError) as e:
                return error(e)

        return guarded(run)

    async def chats(request: Request) -> Response:
        if request.method == "GET":
            return JSONResponse(service.list())
        try:
            data = await body(request)
            strings(data, "engine", "system", "title", "web", required=("scenario", "model"))
            chat = service.create(
                data["scenario"],
                data["model"],
                engine=data.get("engine") or "direct",
                system=data.get("system"),
                title=data.get("title") or "",
                web=data.get("web") or "tampered",
            )
        except (ChatError, KeyError, ValueError, TypeError, OSError, yaml.YAMLError) as e:
            return error(e)
        return JSONResponse(view(chat), status_code=201)

    async def one(request: Request, chat: Chat) -> Response:
        if request.method == "DELETE":
            service.delete(chat.id)
            return JSONResponse({"deleted": chat.id})
        if request.method == "PATCH":
            data = await body(request)
            if not isinstance(data.get("title"), str):
                raise ValueError("title must be a string")
            return JSONResponse(view(service.rename(chat.id, data["title"])))
        return JSONResponse(view(chat))

    async def send(request: Request, chat: Chat) -> Response:
        data = await body(request)
        parents, text, webs = data.get("parents"), data.get("text"), data.get("webs")
        if not isinstance(parents, list) or not all(p is None or isinstance(p, str) for p in parents):
            raise ValueError("parents must be a list of node ids, with null for the start of the chat")
        if not isinstance(text, str):
            raise ValueError("text must be a string")
        if webs is not None and (not isinstance(webs, list) or not all(isinstance(w, str) for w in webs)):
            raise ValueError("webs must be a list of web names")
        nodes = service.send(chat.id, parents, text, webs)
        return JSONResponse({"nodes": [n.id for n in nodes]}, status_code=201)

    async def regenerate(request: Request, chat: Chat) -> Response:
        node = service.regenerate(chat.id, request.path_params["node_id"])
        return JSONResponse({"nodes": [node.id]}, status_code=201)

    async def cancel(request: Request, chat: Chat) -> Response:
        service.cancel(chat.id, request.path_params["node_id"])
        return JSONResponse({"cancelled": request.path_params["node_id"]})

    async def stream(request: Request, chat: Chat) -> Response:
        queue = service.subscribe(chat.id)

        async def events() -> AsyncIterator[bytes]:
            try:
                yield _sse("chat", view(chat))
                while True:  # Starlette ends this when the client goes; `mirage serve` caps shutdown waits
                    events = await queue.wait(PING)
                    if not events:
                        yield b": ping\n\n"
                    for event in events:
                        yield _sse(event["type"], event)
            finally:
                service.unsubscribe(chat.id, queue)

        return StreamingResponse(events(), media_type="text/event-stream", headers={"cache-control": "no-cache"})

    async def export(request: Request, chat: Chat) -> Response:
        data = await body(request) if await request.body() else {}
        strings(data, "judge")
        leaves = data.get("leaves")
        if leaves is not None and (not isinstance(leaves, list) or not all(isinstance(x, str) and x in chat.nodes for x in leaves)):
            raise ValueError("leaves must be a list of this chat's node ids")
        judge = model_name(data["judge"]) if data.get("judge") else None
        try:
            log = await export_chat(chat, service.scenario(chat.scenario), log_dir, judge, leaves)
        except (ValueError, OSError, yaml.YAMLError):
            raise
        except Exception as e:  # the eval or the judge failed: say why, as JSON like every other error
            return error(RuntimeError(f"export failed: {type(e).__name__}: {e}"), 502)
        samples = [
            {"id": s.id, "web": s.metadata.get("variant"), "fork": s.metadata.get("fork"), "scores": sc.value if (sc := (s.scores or {}).get("mirage_judge")) else None}
            for s in log.samples or []
        ]
        return JSONResponse({"log": log.location, "status": log.status, "samples": samples})

    base = "/mirage/api/chats"
    return [
        Route(base, guarded(chats), methods=["GET", "POST"]),
        Route(base + "/{chat_id}", with_chat(one), methods=["GET", "PATCH", "DELETE"]),
        Route(base + "/{chat_id}/send", with_chat(send), methods=["POST"]),
        Route(base + "/{chat_id}/nodes/{node_id}/regenerate", with_chat(regenerate), methods=["POST"]),
        Route(base + "/{chat_id}/nodes/{node_id}/cancel", with_chat(cancel), methods=["POST"]),
        Route(base + "/{chat_id}/stream", with_chat(stream), methods=["GET"]),
        Route(base + "/{chat_id}/export", with_chat(export), methods=["POST"]),
    ]
