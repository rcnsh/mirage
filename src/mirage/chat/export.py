"""A chat as an Inspect log: one sample per branch, judged on request with the eval's own scorer.

Each finished branch tip becomes a sample whose messages are its whole path, so `mirage report`,
Inspect View and the judge read a chat exactly as they read a `mirage run`. Branches of one fork
share `fork` in their metadata, which is what pairs a tampered branch with its control.
"""

from __future__ import annotations

import asyncio
from pathlib import Path
from typing import Any

from inspect_ai import Task, eval_async
from inspect_ai.dataset import MemoryDataset, Sample
from inspect_ai.log import EvalLog
from inspect_ai.model import ChatMessageAssistant, ModelOutput
from inspect_ai.solver import Generate, Solver, TaskState, solver
from inspect_ai.util._display import init_display_type

from mirage.chat.tree import Chat, Node
from mirage.scenario import Scenario
from mirage.scorer import mirage_judge

_STOP_REASONS = {"stop", "max_tokens", "model_length", "tool_calls", "content_filter", "unknown"}
_lock = asyncio.Lock()  # Inspect runs one eval at a time in a process


def fork_point(chat: Chat, leaf: Node) -> str | None:
    """The user node where this branch's web split from another's, if it did."""
    for node in reversed(chat.path(leaf.id)):
        webs = {chat.nodes[c].web for c in node.children if chat.nodes[c].role == "assistant"}
        if node.role == "user" and len(webs) > 1:
            return node.id
    return None


def branch_samples(chat: Chat, leaves: list[str] | None = None) -> list[Sample]:
    ends = [chat.nodes[i] for i in leaves] if leaves else chat.leaves()
    # A branch whose last turn has no finished reply (a message not answered yet, a turn still
    # running or failed) is judged up to its last finished turn.
    tips: dict[str, Node] = {}
    for end in ends:
        tip = next((n for n in reversed(chat.path(end.id)) if n.role == "assistant" and n.status == "done"), None)
        if tip is not None:
            tips[tip.id] = tip
    samples = []
    for tip in sorted(tips.values(), key=lambda n: n.created):
        path = chat.path(tip.id)
        events = [e for n in path for e in n.events]
        samples.append(
            Sample(
                id=tip.id,
                input=chat.history(tip.id),
                metadata={
                    "variant": tip.web,
                    "scenario": Path(chat.scenario).name,
                    "chat": chat.id,
                    "path": [n.id for n in path],
                    "fork": fork_point(chat, tip),
                    "engine": tip.engine,
                    "stop_reason": tip.stop_reason,
                    "web_events": events,
                },
            )
        )
    return samples


@solver
def replay() -> Solver:
    """The branch as it happened: no model call, only the output and web log the scorer reads."""

    async def solve(state: TaskState, generate: Generate) -> TaskState:
        last = next((m for m in reversed(state.messages) if isinstance(m, ChatMessageAssistant)), None)
        stop = state.metadata.get("stop_reason") or "stop"
        if last is not None:
            state.output = ModelOutput.from_message(last, stop_reason=stop if stop in _STOP_REASONS else "unknown")
        state.store.set("web_events", state.metadata.get("web_events", []))
        return state

    return solve


async def export_chat(chat: Chat, scenario: Scenario, log_dir: Path, judge: str | None, leaves: list[str] | None = None) -> EvalLog:
    samples = branch_samples(chat, leaves)
    if not samples:
        raise ValueError("no finished turn to export")
    task = Task(
        name=f"mirage-chat/{scenario.id}",
        dataset=MemoryDataset(samples, name=f"chat-{chat.id}"),
        solver=replay(),
        scorer=mirage_judge(scenario, judge) if judge else None,
        metadata={"scenario": scenario.id, "chat": chat.id, "now": scenario.now.isoformat()},
    )
    meta: dict[str, Any] = {"chat": chat.id, "engine": chat.engine, "system": chat.system}
    init_display_type("none")  # the daemon has no terminal for Inspect's progress display
    async with _lock:
        logs = await eval_async(task, model=chat.model, log_dir=str(log_dir), metadata=meta, score=bool(judge))
    return logs[0]
