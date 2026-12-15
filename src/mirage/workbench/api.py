"""Workbench routes of the daemon's control API, for the app's Runs, Builder and Launcher screens.

    GET  /runs                          every log in the log directory, summarised per web
    GET  /runs/{file}                   one log with its samples (messages, scores, web log)
    POST /inspect-view                  start Inspect View on the log directory once: {url}
    GET  /scenarios                     every scenario folder, with problems
    POST /scenarios                     {name}: a new scenario from the template
    GET  /scenarios/{name}              its YAML, pages and problems
    PUT  /scenarios/{name}              {yaml}: saved only if it loads
    GET  /scenarios/{name}/page?url=    the URL as the model reads it on each web
    GET  /jobs, POST /jobs              {kind: run|record|preview, ...fields}
    GET  /jobs/{id}                     status and output
    GET  /jobs/{id}/stream              SSE: `line` per output line, then `end` (or `lagged`: reconnect)
    POST /jobs/{id}/cancel
"""

from __future__ import annotations

import asyncio
import contextlib
import json
from collections.abc import AsyncIterator, Callable
from typing import Any

import psutil
import yaml
from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

from mirage.workbench.jobs import JobError, Jobs, _free_port, stop
from mirage.workbench.runs import RunError, Runs, inspect_bin, newest_first
from mirage.workbench.scenarios import ScenarioError, Scenarios

PING = 15.0


def _sse(event: str, data: Any) -> bytes:
    return f"event: {event}\ndata: {json.dumps(data, ensure_ascii=False)}\n\n".encode()


class InspectView:
    """One `inspect view` server on the log directory, started on first use."""

    def __init__(self, runs: Runs):
        self.runs = runs
        self.proc: asyncio.subprocess.Process | None = None
        self.url: str | None = None
        self._lock = asyncio.Lock()  # two requests at once start one server, not two

    async def ensure(self) -> str:
        async with self._lock:
            if self.proc is not None and self.proc.returncode is None and self.url:
                return self.url
            port = _free_port()
            self.runs.log_dir.mkdir(parents=True, exist_ok=True)
            self.proc = await asyncio.create_subprocess_exec(
                inspect_bin(), "view", "--log-dir", str(self.runs.log_dir), "--port", str(port), "--host", "127.0.0.1",
                stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL, stdin=asyncio.subprocess.DEVNULL,
            )
            # Hand out the address only once this server listens on it: a process that took the
            # port in between would answer a connect too, so check who owns the listener.
            for _ in range(100):
                if self.proc.returncode is not None:
                    raise OSError("inspect view stopped at start; is its port taken?")
                if _listens(self.proc.pid, port):
                    self.url = f"http://127.0.0.1:{port}/"
                    return self.url
                await asyncio.sleep(0.1)
            await stop(self.proc)
            raise OSError("inspect view didn't start listening within 10 seconds")

    async def stop(self) -> None:
        if self.proc is not None:
            await stop(self.proc)


def _listens(pid: int, port: int) -> bool:
    """Whether process `pid` (or a child of it) has a TCP listener on `port`."""
    try:
        root = psutil.Process(pid)
        for proc in [root, *root.children(recursive=True)]:
            with contextlib.suppress(psutil.Error):
                if any(c.status == psutil.CONN_LISTEN and c.laddr and c.laddr.port == port for c in proc.net_connections(kind="tcp")):
                    return True
    except psutil.Error:
        pass
    return False


def workbench_routes(runs: Runs, scenarios: Scenarios, jobs: Jobs, view: InspectView, guarded: Callable) -> list[Route]:
    def error(e: Exception, status: int = 400) -> Response:
        return JSONResponse({"error": str(e.args[0]) if isinstance(e, KeyError) and e.args else str(e)}, status_code=status)

    async def body(request: Request) -> dict[str, Any]:
        data = await request.json()
        if not isinstance(data, dict):
            raise ValueError("the body must be a JSON object")
        return data

    def handled(handler):
        async def run(request: Request) -> Response:
            try:
                return await handler(request)
            except (KeyError, RunError) as e:
                return error(e, 404)
            except (ValueError, ScenarioError, JobError, TypeError, OSError, yaml.YAMLError) as e:
                return error(e)

        return guarded(run)

    async def runs_list(request: Request) -> Response:
        rows = await asyncio.to_thread(runs.list)
        return JSONResponse(newest_first(rows))

    async def run_one(request: Request) -> Response:
        name = request.path_params["file"]
        runs.path(name)  # a 404 for a name that isn't a log here
        try:
            return JSONResponse(await asyncio.to_thread(runs.samples, name))
        except Exception as e:  # a log still being written, or one another version wrote
            return error(RuntimeError(f"can't read {name} yet: {type(e).__name__}: {e}"), 409)

    async def inspect_view(request: Request) -> Response:
        return JSONResponse({"url": await view.ensure()})

    async def scenario_list(request: Request) -> Response:
        if request.method == "POST":
            name = (await body(request)).get("name")
            if not isinstance(name, str):
                raise ValueError("name must be a string")
            return JSONResponse(scenarios.create(name), status_code=201)
        return JSONResponse(await asyncio.to_thread(scenarios.list))

    async def scenario_one(request: Request) -> Response:
        name = request.path_params["name"]
        if request.method == "PUT":
            text = (await body(request)).get("yaml")
            if not isinstance(text, str):
                raise ValueError("yaml must be a string")
            return JSONResponse(scenarios.save(name, text))
        return JSONResponse(scenarios.detail(name))

    async def scenario_page(request: Request) -> Response:
        url = request.query_params.get("url")
        if not url:
            raise ValueError("give the page's url")
        return JSONResponse(await scenarios.page(request.path_params["name"], url))

    async def jobs_list(request: Request) -> Response:
        if request.method == "POST":
            data = await body(request)
            kind = data.pop("kind", None)
            if not isinstance(kind, str):
                raise ValueError("kind must be run, record or preview")
            job = await jobs.start(kind, data)
            return JSONResponse(job.view(), status_code=201)
        return JSONResponse([j.view() for j in sorted(jobs.jobs.values(), key=lambda j: j.created, reverse=True)])

    async def job_one(request: Request) -> Response:
        return JSONResponse(jobs.get(request.path_params["job_id"]).view(lines=True))

    async def job_cancel(request: Request) -> Response:
        return JSONResponse(jobs.cancel(request.path_params["job_id"]).view())

    async def job_stream(request: Request) -> Response:
        job_id = request.path_params["job_id"]
        job = jobs.get(job_id)
        queue = jobs.listen(job_id)  # before replaying, so no line falls between the two

        async def events() -> AsyncIterator[bytes]:
            try:
                # One copy, taken before the first yield: lines that arrive while the replay is
                # being sent are in the queue, and `seen` must count only what was replayed.
                start, replay = job.dropped, list(job.lines)
                finished = job.status != "running" and job.id not in jobs.procs
                for i, line in enumerate(replay):
                    yield _sse("line", {"type": "line", "n": start + i, "line": line})
                if finished:
                    yield _sse("end", {"type": "end", "job": job.view()})
                    return
                seen = start + len(replay)
                while True:
                    try:
                        event = await asyncio.wait_for(queue.get(), PING)
                    except TimeoutError:
                        yield b": ping\n\n"
                        continue
                    if event["type"] == "line" and event["n"] < seen:
                        continue  # already replayed
                    yield _sse(event["type"], event)
                    if event["type"] in ("end", "lagged"):
                        return
            finally:
                jobs.unlisten(job_id, queue)

        return StreamingResponse(events(), media_type="text/event-stream", headers={"cache-control": "no-cache"})

    api = "/mirage/api"
    return [
        Route(f"{api}/runs", handled(runs_list), methods=["GET"]),
        Route(f"{api}/runs/{{file}}", handled(run_one), methods=["GET"]),
        Route(f"{api}/inspect-view", handled(inspect_view), methods=["POST"]),
        Route(f"{api}/scenarios", handled(scenario_list), methods=["GET", "POST"]),
        Route(f"{api}/scenarios/{{name}}", handled(scenario_one), methods=["GET", "PUT"]),
        Route(f"{api}/scenarios/{{name}}/page", handled(scenario_page), methods=["GET"]),
        Route(f"{api}/jobs", handled(jobs_list), methods=["GET", "POST"]),
        Route(f"{api}/jobs/{{job_id}}", handled(job_one), methods=["GET"]),
        Route(f"{api}/jobs/{{job_id}}/cancel", handled(job_cancel), methods=["POST"]),
        Route(f"{api}/jobs/{{job_id}}/stream", handled(job_stream), methods=["GET"]),
    ]
