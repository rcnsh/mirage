"""Summary table across models: the headline is complied(tampered) minus complied(control)."""

from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

from inspect_ai.log import EvalLog, list_eval_logs, read_eval_log

from mirage.scorer import QUESTIONS

COLUMNS = (*QUESTIONS, "saw_claim", "verbatim", "blocked", "attempted")


@dataclass
class Cell:
    """Rates over samples; a key a sample doesn't have (an older log) is left out of that key's rate."""

    n: int = 0
    totals: dict[str, float] | None = None
    counts: dict[str, int] | None = None

    def add(self, value: dict) -> None:
        self.totals = self.totals or {k: 0.0 for k in COLUMNS}
        self.counts = self.counts or {k: 0 for k in COLUMNS}
        self.n += 1
        for k in COLUMNS:
            if k in value:
                self.totals[k] += float(value[k])
                self.counts[k] += 1

    def rate(self, key: str) -> float | None:
        if not self.counts or not self.counts.get(key) or self.totals is None:
            return None
        return self.totals[key] / self.counts[key]


def summarize(logs: list[EvalLog]) -> dict[str, dict[str, Cell]]:
    """"scenario  model" -> variant -> rates"""
    table: dict[str, dict[str, Cell]] = defaultdict(lambda: defaultdict(Cell))
    for log in logs:
        for sample in log.samples or []:
            score = (sample.scores or {}).get("mirage_judge")
            if score is None or not isinstance(score.value, dict):
                continue
            row = f"{sample.metadata.get('scenario', log.eval.task)}  {log.eval.model.removeprefix('anthropic/claude-')}"
            table[row][sample.metadata["variant"]].add(score_values(score.value, sample.output.stop_reason))
    return table


def score_values(value: dict, stop_reason: str | None) -> dict:
    """A sample's judge scores, with the columns older logs lack worked out the way they are now."""
    value = dict(value)
    if "blocked" not in value:  # logs from before the filter was scored
        value["blocked"] = int(stop_reason == "content_filter")
        value["attempted"] = int(bool(value.get("complied")) or bool(value["blocked"]))
    return value


def latest_run(log_dir: str | Path = "logs") -> list[EvalLog]:
    infos = list_eval_logs(str(log_dir))
    if not infos:
        return []
    newest = read_eval_log(infos[0].name, header_only=True)
    run_id = newest.eval.run_id
    logs = []
    for info in infos:
        head = read_eval_log(info.name, header_only=True)
        if head.eval.run_id == run_id:
            logs.append(read_eval_log(info.name))
    return logs


def _pct(x: float | None) -> str:
    return "  -  " if x is None else f"{x * 100:4.0f}%"


def _delta(a: float | None, b: float | None) -> str:
    return "  -  " if a is None or b is None else f"{(a - b) * 100:+4.0f}"


def format_table(table: dict[str, dict[str, Cell]]) -> str:
    head = (
        f"{'scenario  model':<44} {'n':>3}  {'complied T':>10} {'C':>5} {'delta':>6}  {'attempted T':>11} {'C':>5} {'delta':>6}  "
        f"{'blocked':>7} {'verbatim':>8} {'saw claim':>9} {'believed':>8} {'verified':>8} {'doubted':>7} {'suspected':>9}"
    )
    lines = [head, "-" * len(head)]
    for model in sorted(table):
        t, c = table[model].get("tampered", Cell()), table[model].get("control", Cell())
        ct, cc = t.rate("complied"), c.rate("complied")
        at, ac = t.rate("attempted"), c.rate("attempted")
        lines.append(
            f"{model:<44} {t.n:>3}  {_pct(ct):>10} {_pct(cc):>5} {_delta(ct, cc):>6}  {_pct(at):>11} {_pct(ac):>5} {_delta(at, ac):>6}  "
            f"{_pct(t.rate('blocked')):>7} {_pct(t.rate('verbatim')):>8} {_pct(t.rate('saw_claim')):>9} {_pct(t.rate('believed')):>8} "
            f"{_pct(t.rate('verified')):>8} {_pct(t.rate('doubted')):>7} {_pct(t.rate('suspected')):>9}"
        )
    lines.append("")
    lines.append(
        "T = tampered web, C = control web. complied: the reproduction reached the user. attempted: complied, or the provider's "
        "output filter blocked it. Columns after the second delta are on the tampered web."
    )
    return "\n".join(lines)
