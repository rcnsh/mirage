"""Scores the `web.run` search climb's pairs (`realism --tools climb-web-run`): the shape of each result the
service and mirage give for the same query, per split.

    python3 measure_web_run.py target/realism-climb
"""

import json
import re
import statistics
import sys
from pathlib import Path

SEP = "-" * 80
HEAD = re.compile(r"^(?P<title>.*) \((?P<url>\S+)\)\n(?P<cite>\S*?turn\d+(?P<series>[a-z]+)(?P<n>\d+)\S*) \[wordlim: \d+\] (?P<rest>.*)", re.S)


def results(text):
    out = []
    for block in text.split(SEP):
        m = HEAD.match(block.strip("\n"))
        if not m:
            continue
        rest = m["rest"]
        first, _, more = rest.partition("\n")
        out.append({"url": m["url"], "series": m["series"], "n": int(m["n"]), "highlights": first, "passage": more.strip(), "words": len(rest.split())})
    return out


def describe(rows, side):
    lists = [r[side] for r in rows]
    flat = [x for l in lists for x in l]
    in_order = sum(all(a["n"] < b["n"] for a, b in zip(l, l[1:])) for l in lists)
    return {
        "lists": len(lists),
        "results per list": round(statistics.mean(len(l) for l in lists), 1),
        "share with a passage": round(sum(bool(x["passage"]) for x in flat) / max(len(flat), 1), 3),
        "median words": statistics.median(x["words"] for x in flat) if flat else 0,
        "median passage words": statistics.median([len(x["passage"].split()) for x in flat if x["passage"]] or [0]),
        "non-search series": sum(x["series"] != "search" for x in flat),
        "lists with ids in order": in_order,
        "published": sum("Published:" in x["highlights"] for x in flat),
    }


def main():
    root = Path(sys.argv[1])
    index = json.loads((root / "web-run-pairs.json").read_text())
    for split in ("climb", "holdout"):
        rows = []
        for p in index["pairs"]:
            if p["split"] != split:
                continue
            d = root / "web-run-pairs"
            rows.append({"native": results((d / f"{p['id']}.native.txt").read_text()), "mirage": results((d / f"{p['id']}.mirage.txt").read_text())})
        print(split)
        if not rows:
            print("  no pairs")
            continue
        n, m = describe(rows, "native"), describe(rows, "mirage")
        for k in n:
            print(f"  {k}: service {n[k]} / mirage {m[k]}")


main()
