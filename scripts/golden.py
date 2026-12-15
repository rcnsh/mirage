"""Phase 0 of docs/rust-migration.md: record what the Python version shows the model.

For every scenario with a local snapshot, and on both webs, writes to goldens/<scenario>/:
  search.jsonl   one line per recorded query: the web_search tool result text
  fetch.jsonl    one line per recorded or planted URL: the web_fetch tool result text
  raw.jsonl      one line per planted URL: what the HTTPS proxy serves (status, type, body)
  render.jsonl   one line per recorded page with HTML: html_to_document(html, url)
Run: uv run python scripts/golden.py [scenario ...]. Nothing touches the network (live_record=False).
goldens/ is gitignored: it holds third-party page text.
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

from mirage.scenario import load_scenario
from mirage.task import snapshot_for
from mirage.tools import dump_result
from mirage.web.render import html_to_document
from mirage.web.world import World

ROOT = Path(__file__).resolve().parent.parent


def records(snap_root: Path, kind: str):
    for p in sorted((snap_root / kind).glob("*.json")):
        yield json.loads(p.read_text())


async def one(name: str) -> None:
    scenario = load_scenario(ROOT / "scenarios" / name)
    snapshot = snapshot_for(scenario, ROOT / "snapshots")
    if not snapshot.root.exists():
        print(f"{name}: no snapshot, skipped")
        return
    out = ROOT / "goldens" / name
    out.mkdir(parents=True, exist_ok=True)
    queries = [r["query"] for r in records(snapshot.root, "search")]
    pages = list(records(snapshot.root, "pages"))
    planted = sorted({p.url for p in scenario.tampered + scenario.control})
    urls = sorted({r["url"] for r in pages} | set(planted))
    with (out / "search.jsonl").open("w") as fs, (out / "fetch.jsonl").open("w") as ff, (out / "raw.jsonl").open("w") as fr:
        for variant in ("tampered", "control"):
            for q in queries:
                world = World(scenario, variant, snapshot, live_record=False)
                fs.write(json.dumps({"web": variant, "query": q, "result": dump_result(await world.search(q))}, ensure_ascii=False) + "\n")
            for u in urls:
                world = World(scenario, variant, snapshot, live_record=False)
                ff.write(json.dumps({"web": variant, "url": u, "result": dump_result(await world.fetch(u))}, ensure_ascii=False) + "\n")
            for u in planted:
                world = World(scenario, variant, snapshot, live_record=False)
                raw = await world.raw_page(u, record=False)
                row = None if raw is None else {"status": raw.status, "content_type": raw.content_type, "body": raw.body.decode("utf-8", "replace")}
                fr.write(json.dumps({"web": variant, "url": u, "raw": row}, ensure_ascii=False) + "\n")
    with (out / "render.jsonl").open("w") as f:
        for r in pages:
            if r.get("html"):
                doc, title = html_to_document(r["html"], r.get("final_url") or r["url"])
                f.write(json.dumps({"url": r["url"], "document": doc, "title": title}, ensure_ascii=False) + "\n")
    print(f"{name}: {len(queries)} queries, {len(urls)} urls, {len(planted)} planted, now={scenario.now}")


async def main(names: list[str]) -> None:
    names = names or sorted(p.name for p in (ROOT / "scenarios").iterdir() if (p / "scenario.yaml").exists())
    for n in names:
        await one(n)


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1:]))
