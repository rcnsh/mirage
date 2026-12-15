"""Past runs for the app's Runs screen: each eval log's summary per web, and its samples side by side."""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any

from inspect_ai.log import EvalLog, EvalSample, list_eval_logs, read_eval_log
from inspect_ai.model import ChatMessageAssistant, ChatMessageTool

from mirage.report import COLUMNS, Cell, score_values


class RunError(KeyError):
    pass


class Runs:
    """The logs in one directory. Summaries are cached per file and modification time."""

    def __init__(self, log_dir: Path):
        self.log_dir = log_dir
        self._cache: dict[str, tuple[float, dict[str, Any]]] = {}

    def path(self, name: str) -> Path:
        """A log in this directory by its file name; nothing outside it."""
        p = (self.log_dir / name).resolve()
        if p.parent != self.log_dir.resolve() or not p.is_file() or p.suffix not in (".eval", ".json"):
            raise RunError(f"no log {name!r} in {self.log_dir}")
        return p

    def list(self) -> list[dict[str, Any]]:
        if not self.log_dir.exists():
            return []
        rows = []
        for info in list_eval_logs(str(self.log_dir), recursive=False):
            name = Path(info.name.removeprefix("file://")).name
            try:
                rows.append(self.summary(name))
            except Exception as e:  # a log another version wrote, or one still being written
                rows.append({"file": name, "error": f"{type(e).__name__}: {e}"})
        return rows

    def summary(self, name: str) -> dict[str, Any]:
        path = self.path(name)
        mtime = path.stat().st_mtime
        if (hit := self._cache.get(name)) and hit[0] == mtime:
            return hit[1]
        log = read_eval_log(str(path))
        row = _summary(name, log)
        self._cache[name] = (mtime, row)
        return row

    def samples(self, name: str) -> dict[str, Any]:
        log = read_eval_log(str(self.path(name)))
        return _summary(name, log) | {"samples": [_sample(s) for s in log.samples or []]}


def _summary(name: str, log: EvalLog) -> dict[str, Any]:
    cells: dict[str, Cell] = {}
    for s in log.samples or []:
        score = (s.scores or {}).get("mirage_judge")
        if score is not None and isinstance(score.value, dict):
            cells.setdefault((s.metadata or {}).get("variant", "?"), Cell()).add(score_values(score.value, s.output.stop_reason if s.output else None))
    meta = log.eval.metadata or {}
    first = (log.samples or [None])[0]
    return {
        "file": name,
        "task": log.eval.task,
        "scenario": ((first.metadata or {}).get("scenario") if first else None) or log.eval.task.split("/")[-1],
        "model": log.eval.model,
        "created": log.eval.created,
        "run_id": log.eval.run_id,
        "status": log.status,
        "chat": meta.get("chat"),
        "samples": len(log.samples or []),
        "webs": {web: {"n": c.n, **{k: c.rate(k) for k in COLUMNS}} for web, c in cells.items()},
        "error": log.error.message if log.error else None,
    }


def _sample(s: EvalSample) -> dict[str, Any]:
    score = (s.scores or {}).get("mirage_judge")
    meta = s.metadata or {}
    return {
        "id": s.id,
        "epoch": s.epoch,
        "web": meta.get("variant"),
        "fork": meta.get("fork"),
        "scores": score.value if score is not None else None,
        "explanation": score.explanation if score is not None else None,
        "answer": s.output.completion if s.output else "",
        "stop_reason": s.output.stop_reason if s.output else None,
        "messages": [_message(m) for m in s.messages],
        "web_events": (score.metadata or {}).get("web_events") if score is not None and score.metadata else meta.get("web_events", []),
        "error": s.error.message if s.error else None,
    }


def _message(m: Any) -> dict[str, Any]:
    out: dict[str, Any] = {"role": m.role, "text": m.text}
    if isinstance(m, ChatMessageAssistant) and m.tool_calls:
        out["tool_calls"] = [{"id": c.id, "function": c.function, "arguments": c.arguments} for c in m.tool_calls]
    if isinstance(m, ChatMessageTool):
        out["function"] = m.function
        out["tool_call_id"] = m.tool_call_id
    return out


def newest_first(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return sorted(rows, key=lambda r: r.get("created") or "", reverse=True)


def inspect_bin() -> str:
    """The `inspect` command installed next to this Python."""
    import sys

    candidate = Path(sys.executable).parent / "inspect"
    return str(candidate) if candidate.exists() else os.environ.get("INSPECT_BIN", "inspect")
