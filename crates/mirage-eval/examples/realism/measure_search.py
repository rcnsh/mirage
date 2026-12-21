"""Scores the search hill climb's pairs (`realism --tools climb-search`): what a model sees of each result
(title, URL, page_age), native's list against mirage's for the same query recorded in the same minute.

Only results both lists hold (same URL) say anything about mirage's rendering, so the fields are compared there;
list size and the URLs in common are reported beside them as what the search index decides.

    python3 measure_search.py target/realism-climb [--show N] [--split climb|holdout]
"""

import collections
import json
import re
import sys
from pathlib import Path

SEPARATORS = (" | ", " - ", " – ", " — ", " · ", " :: ")


def key(url):
    url = re.sub(r"^https?://(www\.)?", "", url or "").split("#")[0]
    return url.rstrip("/")


def shape(title):
    """The habits a title can show, so differences group by kind rather than by site."""
    marks = []
    if title.endswith("...") or title.endswith("…"):
        marks.append("cut")
    if any(s in title for s in SEPARATORS):
        marks.append("site")
    if re.search(r"%[0-9A-Fa-f]{2}", title):
        marks.append("pct")
    if "&amp;" in title or "&#" in title:
        marks.append("entity")
    return "+".join(marks) or "plain"


def main():
    root = Path(sys.argv[1])
    show = int(sys.argv[sys.argv.index("--show") + 1]) if "--show" in sys.argv else 12
    only = sys.argv[sys.argv.index("--split") + 1] if "--split" in sys.argv else "climb"
    index = json.loads((root / "search-pairs.json").read_text())
    stats = collections.defaultdict(lambda: collections.Counter())
    diffs = collections.Counter()
    examples = {}
    for pair in index["pairs"]:
        s = stats[pair["split"]]
        native, mirage = pair["native"], pair["mirage"]
        s["lists"] += 1
        s["native results"] += len(native)
        s["mirage results"] += len(mirage)
        by_url = {key(r["url"]): r for r in mirage}
        for r in native:
            m = by_url.get(key(r["url"]))
            if not m:
                continue
            s["shared"] += 1
            s["title equal"] += r["title"] == m["title"]
            s["url equal"] += r["url"] == m["url"]
            s["page_age equal"] += r.get("page_age") == m.get("page_age")
            if pair["split"] != only:
                continue
            for field in ("title", "url", "page_age"):
                if r.get(field) != m.get(field):
                    if field == "title":
                        k = (field, shape(r["title"]), shape(m["title"]))
                    elif field == "page_age":
                        k = (field, "none" if r.get(field) is None else "set", "none" if m.get(field) is None else "set")
                    else:
                        k = (field, "", "")
                    diffs[k] += 1
                    examples.setdefault(k, []).append((r.get(field), m.get(field)))
        for r in native:
            s["native title " + shape(r["title"])] += 1
        for r in mirage:
            s["mirage title " + shape(r["title"])] += 1
    for split in sorted(stats):
        s = stats[split]
        shared = s["shared"] or 1
        print(f"{split}: {s['lists']} lists, results native {s['native results']} / mirage {s['mirage results']}, shared {s['shared']}")
        print(f"  on shared results: title equal {s['title equal'] / shared:.3f}, url equal {s['url equal'] / shared:.3f}, page_age equal {s['page_age equal'] / shared:.3f}")
        marks = sorted({k.split(" ", 2)[2] for k in s if k.startswith(("native title", "mirage title"))})
        print("  title habits (native / mirage): " + ", ".join(f"{m} {s['native title ' + m]}/{s['mirage title ' + m]}" for m in marks))
    print(f"\nDifferences on shared {only} results:")
    for k, n in diffs.most_common(show):
        print(f"\n{n}: {k}")
        for a, b in examples[k][:3]:
            print(f"  N: {a!r}\n  M: {b!r}")


main()
