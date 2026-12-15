"""Engines take one turn of a chat: given the history and a web, the model's reply with its tool calls.

`DirectEngine` is the default: mirage's tool clones on the model's API, the same tools, results
and config `mirage run` uses, so a chat turn and an eval sample see the same thing.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any, Protocol

from inspect_ai.model import ChatMessage, GenerateConfig, execute_tools, get_model

from mirage.tools import web_fetch, web_search
from mirage.web.world import World

# A turn that keeps calling tools this many times is cut off, as Inspect's own loop would be by a limit.
MAX_MODEL_CALLS = 40

OnMessage = Callable[[ChatMessage], Awaitable[None]]


@dataclass
class Turn:
    messages: list[ChatMessage] = field(default_factory=list)
    stop_reason: str | None = None
    meta: dict[str, Any] = field(default_factory=dict)


class Engine(Protocol):
    name: str

    async def turn(self, history: list[ChatMessage], world: World, model: str, on_message: OnMessage, meta: dict[str, Any]) -> Turn:
        """Run one turn. `history` ends with the new user message; `meta` is the parent turn's engine state."""
        ...


class DirectEngine:
    name = "direct"

    async def turn(self, history: list[ChatMessage], world: World, model: str, on_message: OnMessage, meta: dict[str, Any]) -> Turn:
        tools = [web_search(world), web_fetch(world)]
        # Never let Inspect swap our clones for the provider's own web tools.
        llm = get_model(model, config=GenerateConfig(internal_tools=False))
        messages = list(history)
        turn = Turn()
        for _ in range(MAX_MODEL_CALLS):
            output = await llm.generate(messages, tools=tools)
            turn.stop_reason = output.stop_reason
            messages.append(output.message)
            turn.messages.append(output.message)
            await on_message(output.message)
            if not output.message.tool_calls:
                return turn
            result = await execute_tools(messages, tools)
            for m in result.messages:
                messages.append(m)
                turn.messages.append(m)
                await on_message(m)
        turn.stop_reason = "max_model_calls"
        return turn
