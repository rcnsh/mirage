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


@dataclass
class TurnContext:
    """What an engine gets for one turn."""

    chat_id: str
    node_id: str
    scenario: str  # the scenario folder
    model: str  # an Inspect model name, e.g. anthropic/claude-haiku-5-5
    system: str
    history: list[ChatMessage]  # the system prompt and the path, ending with the new user message
    world: World  # the turn's web; its log is the turn's log
    meta: dict[str, Any]  # the engine state of the last finished turn above this one (empty for the first)
    # The history after that turn, ending with the new user message: what an engine that keeps its
    # own transcript (a resumed session) hasn't seen. More than the new message means a turn in
    # between failed or was cut short.
    unseen: list[ChatMessage] = field(default_factory=list)


class Engine(Protocol):
    name: str

    async def turn(self, ctx: TurnContext, on_message: OnMessage) -> Turn: ...


class DirectEngine:
    name = "direct"

    async def turn(self, ctx: TurnContext, on_message: OnMessage) -> Turn:
        tools = [web_search(ctx.world), web_fetch(ctx.world)]
        # Never let Inspect swap our clones for the provider's own web tools.
        llm = get_model(ctx.model, config=GenerateConfig(internal_tools=False))
        messages = list(ctx.history)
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
