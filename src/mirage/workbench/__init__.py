"""The daemon's workbench: past runs, scenarios and jobs, for the desktop app."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path

from mirage.workbench.jobs import Jobs
from mirage.workbench.runs import Runs
from mirage.workbench.scenarios import Scenarios


@dataclass
class Workbench:
    runs: Runs
    scenarios: Scenarios
    jobs: Jobs
    view: object = field(default=None)  # InspectView, made with the routes

    @classmethod
    def at(cls, scenarios_dir: Path, snapshot_dir: Path, log_dir: Path, live: bool) -> Workbench:
        return cls(Runs(log_dir), Scenarios(scenarios_dir, snapshot_dir, live), Jobs(scenarios_dir, snapshot_dir, log_dir, live))
