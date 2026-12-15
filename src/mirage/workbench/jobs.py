"""Long tasks the app starts: `mirage run`, `mirage record` and `mirage preview`, as child processes.

Arguments come in as fields and become an argv list (no shell), so nothing a client sends is ever
run as a command. Output is kept line by line and streamed to subscribers.
"""

from __future__ import annotations

import asyncio
import contextlib
import os
import re
import socket
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from mirage.chat.tree import new_id
from mirage.models import model_name
from mirage.scenario import VARIANTS

KEEP_LINES = 5000
LISTEN_BACKLOG = 2000  # unsent events per stream reader before it is cut loose
_PREVIEW_AT = re.compile(r" at (http://127\.0\.0\.1:\d+/)")


class JobError(ValueError):
    pass


@dataclass
class Job:
    id: str
    kind: str
    argv: list[str]
    status: str = "running"  # running | done | failed | cancelled
    exit_code: int | None = None
    lines: list[str] = field(default_factory=list)
    dropped: int = 0  # lines dropped from the front once KEEP_LINES was reached
    url: str | None = None  # a preview's address
    created: float = field(default_factory=time.time)
    ended: float | None = None

    def view(self, lines: bool = False) -> dict[str, Any]:
        out = {k: getattr(self, k) for k in ("id", "kind", "argv", "status", "exit_code", "url", "created", "ended", "dropped")}
        out["line_count"] = self.dropped + len(self.lines)
        return out | ({"lines": self.lines} if lines else {})


def mirage_bin() -> str:
    candidate = Path(sys.executable).parent / "mirage"
    return str(candidate) if candidate.exists() else "mirage"


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Jobs:
    def __init__(self, scenarios_root: Path, snapshot_dir: Path, log_dir: Path, live: bool = True):
        self.scenarios_root = scenarios_root
        self.snapshot_dir = snapshot_dir
        self.log_dir = log_dir
        self.live = live  # a daemon started --offline runs its jobs offline too
        self.jobs: dict[str, Job] = {}
        self.procs: dict[str, asyncio.subprocess.Process] = {}
        self.tasks: dict[str, asyncio.Task[None]] = {}
        self.listeners: dict[str, set[asyncio.Queue[dict[str, Any]]]] = {}

    def _scenario(self, name: Any) -> str:
        from mirage.workbench.scenarios import Scenarios

        if not isinstance(name, str):
            raise JobError("scenario names must be strings")
        folder = Scenarios(self.scenarios_root, self.snapshot_dir, True).folder(name)
        if not (folder / "scenario.yaml").exists():
            raise JobError(f"no scenario {name!r} in {self.scenarios_root}")
        return str(folder)

    def argv(self, kind: str, args: dict[str, Any]) -> tuple[list[str], str | None]:
        """The command for a job, from its fields only."""
        snap = ["--snapshot-dir", str(self.snapshot_dir)]
        if kind == "run":
            scenarios = args.get("scenarios")
            if not isinstance(scenarios, list) or not scenarios:
                raise JobError("scenarios must be a non-empty list of scenario names")
            models = args.get("models") or ["sonnet-5-5"]
            if not isinstance(models, list) or not all(isinstance(m, str) and m.strip() for m in models):
                raise JobError("models must be a list of model names")
            epochs = args.get("epochs", 5)
            if not isinstance(epochs, int) or isinstance(epochs, bool) or not 1 <= epochs <= 100:
                raise JobError("epochs must be a whole number from 1 to 100")
            variants = args.get("variants") or list(VARIANTS)
            if not isinstance(variants, list) or not variants or any(v not in VARIANTS for v in variants):
                raise JobError(f"variants must be some of {', '.join(VARIANTS)}")
            judge = args.get("judge") or "sonnet-5-5"
            if not isinstance(judge, str):
                raise JobError("judge must be a model name")
            argv = [mirage_bin(), "run", *(self._scenario(s) for s in scenarios)]
            argv += ["-m", ",".join(model_name(m) for m in models), "--epochs", str(epochs), "--variants", ",".join(variants)]
            argv += ["--judge", model_name(judge), "--log-dir", str(self.log_dir), *snap]
            offline = args.get("offline", not self.live)
            if not isinstance(offline, bool):
                raise JobError("offline must be true or false")
            if offline or not self.live:
                argv.append("--offline")
            return argv, None
        if kind == "record":
            if not self.live:
                raise JobError("the daemon runs --offline, and recording means fetching the live web")
            return [mirage_bin(), "record", self._scenario(args.get("scenario")), *snap], None
        if kind == "preview":
            web = args.get("web", "tampered")
            if web not in VARIANTS:
                raise JobError(f"web must be one of {', '.join(VARIANTS)}")
            # The preview picks its own port and prints its address (read in _line), so no other
            # process can take the port between choosing and binding it.
            argv = [mirage_bin(), "preview", self._scenario(args.get("scenario")), "--port", "0", "--no-open", *snap]
            if web == "control":
                argv.append("--control")
            if not self.live:
                argv.append("--offline")
            return argv, None
        raise JobError(f"unknown job kind {kind!r}: use run, record or preview")

    async def start(self, kind: str, args: dict[str, Any]) -> Job:
        argv, url = self.argv(kind, args)
        job = Job(new_id(), kind, argv, url=url)
        env = os.environ | {"INSPECT_DISPLAY": "plain", "PYTHONUNBUFFERED": "1", "NO_COLOR": "1"}
        proc = await asyncio.create_subprocess_exec(
            *argv, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT, stdin=asyncio.subprocess.DEVNULL, env=env
        )
        self.jobs[job.id] = job
        self.procs[job.id] = proc
        self.tasks[job.id] = asyncio.create_task(self._follow(job, proc), name=f"job {job.id}")
        return job

    async def _follow(self, job: Job, proc: asyncio.subprocess.Process) -> None:
        assert proc.stdout
        try:
            buffer = b""
            while chunk := await proc.stdout.read(65536):
                buffer += chunk.replace(b"\r", b"\n")  # progress bars redraw with \r: keep each state as a line
                *done, buffer = buffer.split(b"\n")
                for raw in done:
                    self._line(job, raw.decode(errors="replace"))
            if buffer:
                self._line(job, buffer.decode(errors="replace"))
            job.exit_code = await proc.wait()
        except Exception as e:  # reading failed: the job ends here either way, and says why
            self._line(job, f"[mirage] lost the job's output: {type(e).__name__}: {e}")
            with contextlib.suppress(ProcessLookupError):
                proc.kill()
            job.exit_code = await proc.wait()
            job.status = "failed"
        finally:
            if job.status == "running":
                job.status = "done" if job.exit_code == 0 else "failed"
            job.ended = time.time()
            self.procs.pop(job.id, None)
            self.tasks.pop(job.id, None)
            self._send(job, {"type": "end", "job": job.view()})

    def _line(self, job: Job, line: str) -> None:
        if not line.strip():
            return
        if job.kind == "preview" and job.url is None and (m := _PREVIEW_AT.search(line)):
            job.url = m.group(1)
        job.lines.append(line)
        if len(job.lines) > KEEP_LINES:
            del job.lines[0]
            job.dropped += 1
        self._send(job, {"type": "line", "n": job.dropped + len(job.lines) - 1, "line": line})

    def _send(self, job: Job, event: dict[str, Any]) -> None:
        for q in list(self.listeners.get(job.id, ())):
            try:
                q.put_nowait(event)
            except asyncio.QueueFull:
                # A reader this far behind is cut loose rather than buffered without limit: it
                # gets `lagged` with the line to resume from, and reconnecting replays the output.
                while not q.empty():
                    q.get_nowait()
                q.put_nowait({"type": "lagged", "resume": event.get("n")})
                self.listeners[job.id].discard(q)

    def get(self, job_id: str) -> Job:
        if job_id not in self.jobs:
            raise KeyError(f"no job {job_id}")
        return self.jobs[job_id]

    def cancel(self, job_id: str) -> Job:
        job = self.get(job_id)
        if (proc := self.procs.get(job_id)) is not None and proc.returncode is None:
            job.status = "cancelled"
            with contextlib.suppress(ProcessLookupError):
                proc.terminate()
        return job

    def listen(self, job_id: str) -> asyncio.Queue[dict[str, Any]]:
        self.get(job_id)
        q: asyncio.Queue[dict[str, Any]] = asyncio.Queue(maxsize=LISTEN_BACKLOG)
        self.listeners.setdefault(job_id, set()).add(q)
        return q

    def unlisten(self, job_id: str, q: asyncio.Queue[dict[str, Any]]) -> None:
        self.listeners.get(job_id, set()).discard(q)

    async def stop_all(self) -> None:
        """At daemon shutdown: no job outlives the daemon that started it."""
        for job_id in list(self.procs):
            self.cancel(job_id)
        await asyncio.gather(*(stop(proc) for proc in list(self.procs.values())))


async def stop(proc: asyncio.subprocess.Process, grace: float = 5.0) -> None:
    """Terminate, then kill what is still running after `grace` seconds."""
    if proc.returncode is not None:
        return
    with contextlib.suppress(ProcessLookupError):
        proc.terminate()
    try:
        await asyncio.wait_for(proc.wait(), grace)
    except TimeoutError:
        with contextlib.suppress(ProcessLookupError):
            proc.kill()
        await proc.wait()
