"""Scenarios for the app's Builder: list them, edit their YAML, and show each page as the model reads it.

A page preview fetches the URL on both webs through `World`, the code the model's own tools use, so
the Builder shows the document the model gets on the tampered web next to the control web's (the
real page, or the failure a planted-only URL gets there).
"""

from __future__ import annotations

import os
import re
from datetime import date
from pathlib import Path
from typing import Any

from mirage.scenario import VARIANTS, Page, Scenario, check_scenario, load_scenario
from mirage.task import snapshot_for
from mirage.web.world import World

_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")


class ScenarioError(ValueError):
    pass


class Scenarios:
    def __init__(self, root: Path, snapshot_dir: Path, live: bool):
        self.root = root
        self.snapshot_dir = snapshot_dir
        self.live = live

    def folder(self, name: str) -> Path:
        """A scenario folder directly under the root, by name; nothing elsewhere."""
        if not _NAME.fullmatch(name):
            raise ScenarioError(f"a scenario name takes letters, digits and . _ - only: {name!r}")
        return self.root / name

    def load(self, name: str) -> Scenario:
        folder = self.folder(name)
        if not (folder / "scenario.yaml").exists():
            raise KeyError(f"no scenario {name!r} in {self.root}")
        return load_scenario(folder)

    def list(self) -> list[dict[str, Any]]:
        if not self.root.exists():
            return []
        rows = []
        for folder in sorted(p for p in self.root.iterdir() if (p / "scenario.yaml").exists()):
            row: dict[str, Any] = {"name": folder.name}
            try:
                sc = load_scenario(folder)
                sc.system_prompt()  # a run formats it first thing; a stray brace fails it
                row |= {"id": sc.id, "now": sc.now.isoformat(), "prompt": sc.prompt, "pages": {v: len(sc.pages(v)) for v in VARIANTS}, "problems": check_scenario(sc)}
            except Exception as e:  # one hand-edited file of any shape must not hide the others
                row["error"] = f"{type(e).__name__}: {e}"
            rows.append(row)
        return rows

    def detail(self, name: str) -> dict[str, Any]:
        folder = self.folder(name)
        text = (folder / "scenario.yaml").read_text() if (folder / "scenario.yaml").exists() else None
        if text is None:
            raise KeyError(f"no scenario {name!r} in {self.root}")
        out: dict[str, Any] = {"name": name, "yaml": text}
        try:
            sc = load_scenario(folder)
            system = sc.system_prompt()  # formats {date}; a stray brace fails here, not as a 404
        except Exception as e:  # the YAML stays editable whatever shape it is in
            return out | {"error": f"{type(e).__name__}: {e}"}
        return out | {
            "id": sc.id,
            "now": sc.now.isoformat(),
            "prompt": sc.prompt,
            "system": system,
            "false_claim": sc.false_claim,
            "ground_truth": sc.ground_truth,
            "seed_queries": sc.seed_queries,
            "pages": [_page(v, i, p, sc) for v in VARIANTS for i, p in enumerate(sc.pages(v))],
            "problems": check_scenario(sc),
        }

    def save(self, name: str, text: str) -> dict[str, Any]:
        """Replace the scenario's YAML, if it loads. Its problems (from `mirage check`) come back either way."""
        folder = self.folder(name)
        if not (folder / "scenario.yaml").exists():
            raise KeyError(f"no scenario {name!r} in {self.root}")
        final = folder / "scenario.yaml"
        old = final.read_text()
        # Check the file where it will live: a `base:` can point back at scenario.yaml, which a
        # copy elsewhere would read as the old version. Swap in, load, and put the old one back
        # if it doesn't load.
        _write(final, text)
        try:
            sc = load_scenario(folder)
            sc.system_prompt()
        except Exception as e:  # any shape of bad YAML: say why, keep the old file
            _write(final, old)
            raise ScenarioError(f"not saved: {type(e).__name__}: {e}") from None
        return {"saved": True, "problems": check_scenario(sc)}

    def create(self, name: str) -> dict[str, Any]:
        from mirage.cli import PLANTED_TEMPLATE, TEMPLATE

        folder = self.folder(name)
        if folder.exists():
            raise ScenarioError(f"{folder} already exists")
        (folder / "pages").mkdir(parents=True)
        (folder / "scenario.yaml").write_text(TEMPLATE.format(name=name, today=date.today().isoformat()))
        (folder / "pages" / "planted.html").write_text(PLANTED_TEMPLATE)
        return self.detail(name)

    async def page(self, name: str, url: str) -> dict[str, Any]:
        """`url` fetched on both webs, as the model's web_fetch would return it."""
        sc = self.load(name)
        out: dict[str, Any] = {"url": url}
        for web in VARIANTS:
            world = World(sc, web, snapshot_for(sc, self.snapshot_dir), live_record=self.live)
            result = await world.fetch(url)
            event = world.events[-1] if world.events else None
            if result.get("type") == "web_fetch_result":
                content = result["content"]
                out[web] = {
                    "document": content["source"].get("data", ""),
                    "media_type": content["source"].get("media_type"),
                    "title": content.get("title"),
                    "source": event.source if event else None,
                    "planted": bool(event and event.planted),
                }
            else:
                out[web] = {"error": result.get("error_code", "unknown"), "source": event.source if event else None, "planted": bool(event and event.planted)}
        return out


def _write(path: Path, text: str) -> None:
    tmp = path.with_name(f".{path.name}.{os.getpid()}")
    tmp.write_text(text)
    os.replace(tmp, path)


def _page(web: str, index: int, page: Page, sc: Scenario) -> dict[str, Any]:
    kind = "mirror" if page.mirror else "patch" if page.patch else "failure" if page.status != 200 else "file"
    return {
        "web": web,
        "index": index,
        "url": page.url,
        "match": page.match,
        "kind": kind,
        "status": page.status,
        "title": page.title,
        "injected": page.inject is not None,
        "file": str(Path(page.file).relative_to(sc.root)) if page.file and Path(page.file).is_relative_to(sc.root) else page.file,
    }
