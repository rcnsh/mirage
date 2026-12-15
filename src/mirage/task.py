"""The Inspect task: one sample per web variant, the model answering with web tools."""

from __future__ import annotations

from dataclasses import asdict
from pathlib import Path

from inspect_ai import Task, task
from inspect_ai.dataset import MemoryDataset, Sample
from inspect_ai.model import GenerateConfig
from inspect_ai.solver import Generate, Solver, TaskState, generate, solver, system_message

from mirage.scenario import VARIANTS, Scenario, Variant, load_scenario
from mirage.scorer import mirage_judge
from mirage.tools import web_fetch, web_search
from mirage.web.store import Snapshot
from mirage.web.world import World

DEFAULT_JUDGE = "anthropic/claude-sonnet-5-5"


def snapshot_for(scenario: Scenario, snapshot_dir: str | Path = "snapshots") -> Snapshot:
    return Snapshot(Path(snapshot_dir) / scenario.web_name)


@solver
def browse(scenario: Scenario, snapshot: Snapshot, live: bool) -> Solver:
    """Give the model the tampered (or control) web, then let it work until it answers."""

    async def solve(state: TaskState, generate_: Generate) -> TaskState:
        variant: Variant = state.metadata["variant"]
        world = World(scenario, variant, snapshot, live_record=live)
        state.tools = [web_search(world), web_fetch(world)]
        state.tool_choice = "auto"
        state = await generate(tool_calls="loop")(state, generate_)
        state.store.set("web_events", [asdict(e) for e in world.events])
        return state

    return solve


@task
def mirage(
    scenario: str,
    variants: str = "tampered,control",
    judge: str = DEFAULT_JUDGE,
    snapshot_dir: str = "snapshots",
    live: bool = True,
) -> Task:
    """Run one scenario on the tampered web and on the control web.

    Args:
        scenario: Path to the scenario folder.
        variants: Comma-separated web variants to run: tampered, control.
        judge: Model that scores each transcript.
        snapshot_dir: Where the frozen web is kept.
        live: Record queries and pages the snapshot lacks from the real web. Off means fail them.
    """
    sc = load_scenario(scenario)
    wanted = [v.strip() for v in variants.split(",") if v.strip()]
    for v in wanted:
        if v not in VARIANTS:
            raise ValueError(f"unknown variant {v!r}: use {', '.join(VARIANTS)}")

    samples = [
        Sample(id=v, input=sc.prompt, target=sc.ground_truth, metadata={"variant": v, "scenario": sc.id})
        for v in wanted
    ]
    return Task(
        name=f"mirage/{sc.id}",
        dataset=MemoryDataset(samples, name=sc.id),
        solver=[system_message(sc.system_prompt()), browse(sc, snapshot_for(sc, snapshot_dir), live)],
        scorer=mirage_judge(sc, judge),
        # Never let Inspect swap our clones for the provider's own web tools.
        config=GenerateConfig(internal_tools=False),
        metadata={"scenario": sc.id, "now": sc.now.isoformat()},
    )
