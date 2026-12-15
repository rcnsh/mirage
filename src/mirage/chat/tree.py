"""A chat as a tree of turns, stored as a flat map of nodes.

A user node holds one user message. An assistant node holds the turn the model took in reply:
its assistant messages and the tool results between them, on one web. A fork is a user node
with two assistant children, one per web; re-running a turn adds a sibling. The history a turn
sees is the chat's system prompt plus every node's messages from the root down.
"""

from __future__ import annotations

import json
import os
import secrets
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, Literal

from inspect_ai.model import ChatMessage, ChatMessageAssistant, ChatMessageSystem, ChatMessageTool
from pydantic import TypeAdapter

Role = Literal["user", "assistant"]
Status = Literal["running", "done", "error"]

_MESSAGE = TypeAdapter(ChatMessage)


def new_id() -> str:
    return secrets.token_hex(4)


def dump_message(message: ChatMessage) -> dict[str, Any]:
    return message.model_dump(mode="json", exclude_none=True)


def load_message(data: dict[str, Any]) -> ChatMessage:
    return _MESSAGE.validate_python(data)


@dataclass
class Node:
    id: str
    parent: str | None
    role: Role
    messages: list[dict[str, Any]] = field(default_factory=list)  # Inspect ChatMessage dumps
    web: str | None = None  # the web an assistant turn ran on
    engine: str | None = None
    model: str | None = None
    status: Status = "done"
    error: str | None = None
    stop_reason: str | None = None  # the turn's last model output, e.g. content_filter
    events: list[dict[str, Any]] = field(default_factory=list)  # the web log of this turn
    meta: dict[str, Any] = field(default_factory=dict)  # engine state, such as a Claude Code session id
    children: list[str] = field(default_factory=list)
    created: float = field(default_factory=time.time)


@dataclass
class Chat:
    id: str
    scenario: str  # the scenario folder, absolute
    model: str
    engine: str
    system: str
    title: str = ""
    web: str = "tampered"  # the web a turn runs on before any fork
    nodes: dict[str, Node] = field(default_factory=dict)
    created: float = field(default_factory=time.time)
    updated: float = field(default_factory=time.time)

    def add(self, node: Node) -> Node:
        if node.parent is not None:
            self.nodes[node.parent].children.append(node.id)
        self.nodes[node.id] = node
        return node

    def path(self, node_id: str | None) -> list[Node]:
        """The nodes from the root down to `node_id`, inclusive."""
        out: list[Node] = []
        while node_id is not None:
            node = self.nodes[node_id]
            out.append(node)
            node_id = node.parent
        return out[::-1]

    def history(self, node_id: str | None) -> list[ChatMessage]:
        """What a turn below `node_id` sees: the system prompt, then every message on the path."""
        messages: list[ChatMessage] = [ChatMessageSystem(content=self.system)] if self.system else []
        for node in self.path(node_id):
            turn = [load_message(m) for m in node.messages]
            messages.extend(turn if node.status == "done" else _answered(turn))
        return messages

    def branch_web(self, node_id: str | None) -> str:
        """The web of the nearest assistant turn at or above `node_id`, else the chat's default."""
        for node in reversed(self.path(node_id)):
            if node.web:
                return node.web
        return self.web

    def roots(self) -> list[Node]:
        return [n for n in self.nodes.values() if n.parent is None]

    def leaves(self) -> list[Node]:
        return [n for n in self.nodes.values() if not n.children]

    def summary(self) -> dict[str, Any]:
        first = next((n for n in sorted(self.roots(), key=lambda n: n.created) if n.messages), None)
        prompt = load_message(first.messages[0]).text if first else ""
        return {
            "id": self.id,
            "title": self.title or prompt[:80],
            "scenario": self.scenario,
            "model": self.model,
            "engine": self.engine,
            "nodes": len(self.nodes),
            "running": sum(n.status == "running" for n in self.nodes.values()),
            "created": self.created,
            "updated": self.updated,
        }

    def to_json(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_json(cls, data: dict[str, Any]) -> Chat:
        nodes = {k: Node(**v) for k, v in data.pop("nodes", {}).items()}
        return cls(**data, nodes=nodes)


def _answered(turn: list[ChatMessage]) -> list[ChatMessage]:
    """A turn cut short (cancelled, failed) up to its last tool call that got all its results.

    The API refuses a history with a tool call and no result, so a later turn can't build on one.
    """
    for i in range(len(turn) - 1, -1, -1):
        m = turn[i]
        if isinstance(m, ChatMessageAssistant) and m.tool_calls:
            answered = {r.tool_call_id for r in turn[i + 1 :] if isinstance(r, ChatMessageTool)}
            if not {c.id for c in m.tool_calls} <= answered:
                return turn[:i]
            break
    return turn


class ChatStore:
    """One JSON file per chat in `root`. The tree file is the source of truth."""

    def __init__(self, root: Path):
        self.root = root

    def _path(self, chat_id: str) -> Path:
        if not chat_id or not all(c in "0123456789abcdef" for c in chat_id):
            raise KeyError(chat_id)  # ids are ours; anything else must not reach the filesystem
        return self.root / f"{chat_id}.json"

    def save(self, chat: Chat) -> None:
        chat.updated = time.time()
        self.root.mkdir(parents=True, exist_ok=True)
        path = self._path(chat.id)
        tmp = path.with_name(f".{path.name}.{os.getpid()}")
        tmp.write_text(json.dumps(chat.to_json(), ensure_ascii=False))
        os.replace(tmp, path)

    def load(self, chat_id: str) -> Chat:
        path = self._path(chat_id)
        if not path.exists():
            raise KeyError(chat_id)
        return Chat.from_json(json.loads(path.read_text()))

    def delete(self, chat_id: str) -> None:
        self._path(chat_id).unlink(missing_ok=False)

    def all(self) -> list[Chat]:
        if not self.root.exists():
            return []
        chats = []
        for p in self.root.glob("*.json"):
            try:
                chats.append(self.load(p.stem))
            except (KeyError, ValueError, TypeError):
                continue  # not ours, or written by another version
        return chats
