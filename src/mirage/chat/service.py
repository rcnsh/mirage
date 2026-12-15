"""Chats in the daemon: create them, send turns on one web or both, and stream what changes.

Every change to a node is saved, then published to the chat's subscribers as the whole node, so a
client keeps a map of nodes and replaces each one it hears about.
"""

from __future__ import annotations

import asyncio
import logging
import time
from dataclasses import asdict
from pathlib import Path
from typing import Any

from inspect_ai.model import ChatMessage, ChatMessageUser

from mirage.chat.engines import DirectEngine, Engine, TurnContext
from mirage.chat.tree import Chat, ChatStore, Node, dump_message, new_id
from mirage.models import model_name
from mirage.scenario import VARIANTS, Scenario, load_scenario
from mirage.task import snapshot_for
from mirage.web.world import World

log = logging.getLogger(__name__)


class ChatError(ValueError):
    """A request the chat can't take: an unknown node, web or engine."""


class Subscription:
    """Node updates for one client, newest state per node.

    An update replaces any unsent one for the same node, so a client that reads slowly holds at
    most one copy of each node, never a backlog of every message a turn has added.
    """

    def __init__(self) -> None:
        self._pending: dict[str, dict[str, Any]] = {}
        self._ready = asyncio.Event()

    def put(self, event: dict[str, Any]) -> None:
        node_id = event["node"]["id"]
        self._pending.pop(node_id, None)  # re-insert, so updates keep the order of their latest change
        self._pending[node_id] = event
        self._ready.set()

    def empty(self) -> bool:
        return not self._pending

    def take(self) -> list[dict[str, Any]]:
        events, self._pending = list(self._pending.values()), {}
        self._ready.clear()
        return events

    async def wait(self, timeout: float) -> list[dict[str, Any]]:
        """The pending updates, waiting up to `timeout` seconds for one; empty on timeout."""
        if not self._pending:
            try:
                await asyncio.wait_for(self._ready.wait(), timeout)
            except TimeoutError:
                return []
        return self.take()


class ChatService:
    def __init__(self, store: ChatStore, snapshot_dir: Path, live: bool, engines: dict[str, Engine] | None = None):
        self.store = store
        self.snapshot_dir = snapshot_dir
        self.live = live
        self.engines: dict[str, Engine] = engines or {"direct": DirectEngine()}
        self.chats: dict[str, Chat] = {}
        self.scenarios: dict[str, Scenario] = {}
        self.subscribers: dict[str, set[Subscription]] = {}
        self.tasks: dict[str, asyncio.Task[None]] = {}  # node id -> its running turn

    # chats

    def chat(self, chat_id: str) -> Chat:
        if chat_id not in self.chats:
            chat = self.store.load(chat_id)
            if _interrupted(chat):
                self.store.save(chat)
            self.chats[chat_id] = chat
        return self.chats[chat_id]

    def list(self) -> list[dict[str, Any]]:
        stored = {c.id: c for c in self.store.all() if c.id not in self.chats}
        for c in stored.values():
            _interrupted(c)  # only chats this daemon has loaded can have turns running
        known = stored | self.chats
        return sorted((c.summary() for c in known.values()), key=lambda s: s["updated"], reverse=True)

    def scenario(self, path: str) -> Scenario:
        if path not in self.scenarios:
            self.scenarios[path] = load_scenario(path)
        return self.scenarios[path]

    def create(self, scenario: str, model: str, engine: str = "direct", system: str | None = None, title: str = "", web: str = "tampered") -> Chat:
        if engine not in self.engines:
            raise ChatError(f"unknown engine {engine!r}: use {', '.join(self.engines)}")
        if (check := getattr(self.engines[engine], "check_model", None)) and (problem := check(model_name(model))):
            raise ChatError(problem)
        if web not in VARIANTS:
            raise ChatError(f"unknown web {web!r}: use {', '.join(VARIANTS)}")
        path = str(Path(scenario).resolve())
        sc = self.scenario(path)
        chat = Chat(id=new_id(), scenario=path, model=model_name(model), engine=engine, system=sc.system_prompt() if system is None else system, title=title, web=web)
        self.chats[chat.id] = chat
        self.store.save(chat)
        return chat

    def rename(self, chat_id: str, title: str) -> Chat:
        chat = self.chat(chat_id)
        chat.title = title.strip()
        self.store.save(chat)
        return chat

    def delete(self, chat_id: str) -> None:
        chat = self.chat(chat_id)
        for node_id in chat.nodes:
            if task := self.tasks.get(node_id):
                task.cancel()
        self.store.delete(chat_id)
        self.chats.pop(chat_id, None)

    # turns

    def send(self, chat_id: str, parents: list[str | None], text: str, webs: list[str] | None = None) -> list[Node]:
        """Add the user's message under each parent, and run a turn on each web below it.

        `webs` defaults to the web of the parent's branch (the chat's own before any fork), so after
        a fork the same message sent to both branch tips continues each on its own web. Two webs
        under one parent is a fork.
        """
        chat = self.chat(chat_id)
        if not text.strip():
            raise ChatError("the message is empty")
        if not parents:
            raise ChatError("no parent given; use null for the start of the chat")
        for p in parents:
            if p is not None and p not in chat.nodes:
                raise ChatError(f"no node {p!r} in chat {chat_id}")
            if p is not None and chat.nodes[p].role != "assistant":
                raise ChatError(f"node {p!r} is a user message; send below an assistant turn")
            if p is not None and chat.nodes[p].status == "running":
                raise ChatError(f"node {p!r} is still running")
        for w in webs or []:
            if w not in VARIANTS:
                raise ChatError(f"unknown web {w!r}: use {', '.join(VARIANTS)}")
        created: list[Node] = []
        for parent in parents:
            user = chat.add(Node(id=new_id(), parent=parent, role="user", messages=[dump_message(ChatMessageUser(content=text))]))
            created.append(user)
            for web in dict.fromkeys(webs or [chat.branch_web(parent)]):
                created.append(self._start(chat, user, web))
        self.store.save(chat)
        # The parents' child lists changed too: a client replacing nodes it hears about needs them.
        for node in [*(chat.nodes[p] for p in dict.fromkeys(parents) if p is not None), *created]:
            self._publish(chat, node)
        return created

    def regenerate(self, chat_id: str, node_id: str) -> Node:
        """Run an assistant turn again, as a sibling on the same web."""
        chat = self.chat(chat_id)
        node = chat.nodes.get(node_id)
        if node is None or node.role != "assistant" or node.parent is None:
            raise ChatError(f"no assistant turn {node_id!r} in chat {chat_id}")
        user = chat.nodes[node.parent]
        sibling = self._start(chat, user, node.web or chat.web)
        self.store.save(chat)
        self._publish(chat, user)  # its child list changed
        self._publish(chat, sibling)
        return sibling

    def cancel(self, chat_id: str, node_id: str) -> None:
        if node_id not in self.chat(chat_id).nodes:  # the task map is daemon-wide; only this chat's turns
            raise ChatError(f"no node {node_id!r} in chat {chat_id}")
        if task := self.tasks.get(node_id):
            task.cancel()

    def _start(self, chat: Chat, user: Node, web: str) -> Node:
        node = chat.add(Node(id=new_id(), parent=user.id, role="assistant", web=web, engine=chat.engine, model=chat.model, status="running"))
        self.tasks[node.id] = asyncio.create_task(self._run(chat, node), name=f"chat {chat.id} turn {node.id}")
        return node

    async def _run(self, chat: Chat, node: Node) -> None:
        world: World | None = None

        async def on_message(message: ChatMessage) -> None:
            node.messages.append(dump_message(message))
            node.events = [asdict(e) for e in world.events] if world else []
            self.store.save(chat)
            self._publish(chat, node)

        try:
            # Setup failures (a scenario folder gone, an engine this daemon lacks) are the turn's error too.
            engine = self.engines.get(chat.engine)
            if engine is None:
                raise ChatError(f"this daemon has no {chat.engine!r} engine")
            sc = self.scenario(chat.scenario)
            world = World(sc, node.web or chat.web, snapshot_for(sc, self.snapshot_dir), live_record=self.live)
            # The engine state of the turn this one follows, such as the session a harness resumes.
            # (a finished one: a turn that failed or was cut short left no state to build on)
            before = next((n for n in reversed(chat.path(node.parent)) if n.role == "assistant" and n.status == "done"), None)
            history = chat.history(node.parent)
            known = len(chat.history(before.id)) if before else (1 if chat.system else 0)
            ctx = TurnContext(
                chat_id=chat.id,
                node_id=node.id,
                scenario=chat.scenario,
                model=chat.model,
                system=chat.system,
                history=history,
                world=world,
                meta=dict(before.meta) if before else {},
                unseen=history[known:],
            )
            turn = await engine.turn(ctx, on_message)
            node.stop_reason, node.meta, node.status = turn.stop_reason, turn.meta, "done"
        except asyncio.CancelledError:
            node.status, node.error = "error", "cancelled"
        except Exception as e:  # a failed turn is the node's state, not the daemon's
            log.exception("chat %s turn %s failed", chat.id, node.id)
            node.status, node.error = "error", f"{type(e).__name__}: {e}"
        finally:
            if world is not None:
                node.events = [asdict(e) for e in world.events]
            self.tasks.pop(node.id, None)
            if chat.id in self.chats:  # not deleted meanwhile
                self.store.save(chat)
            self._publish(chat, node)

    async def wait(self, chat_id: str) -> None:
        """Until every running turn of the chat has finished (for the CLI and tests)."""
        chat = self.chat(chat_id)
        running = [t for nid, t in self.tasks.items() if nid in chat.nodes]
        if running:
            await asyncio.gather(*running, return_exceptions=True)

    # streaming

    def subscribe(self, chat_id: str) -> Subscription:
        self.chat(chat_id)
        sub = Subscription()
        self.subscribers.setdefault(chat_id, set()).add(sub)
        return sub

    def unsubscribe(self, chat_id: str, sub: Subscription) -> None:
        self.subscribers.get(chat_id, set()).discard(sub)

    def _publish(self, chat: Chat, node: Node) -> None:
        subs = self.subscribers.get(chat.id)
        if not subs:
            return
        event = {"type": "node", "chat": chat.id, "node": asdict(node), "at": time.time()}
        for sub in subs:
            sub.put(event)


def _interrupted(chat: Chat) -> bool:
    """Mark turns a stopped daemon left running as failed. True if any were."""
    found = False
    for node in chat.nodes.values():
        if node.status == "running":
            node.status, node.error = "error", "interrupted: the daemon stopped during this turn"
            found = True
    return found
