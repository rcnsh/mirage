"""Scores the hill climb's pairs: how far mirage's rendering of each page is from the native tool's, line by line.

`python3 measure.py DIR [--show N]`, where DIR holds `pairs.json` and `pairs/` (written by `realism --tools
climb-fetch`). Prints each split's mean distance (1 - difflib's ratio over lines), exact matches and title matches,
then the differences seen on the most climb pages, by the shape of the lines each side has where the other differs.
"""

import collections
import difflib
import json
import re
import sys
from pathlib import Path


def shape(line):
    """A line's form without its words: markup and punctuation kept, words and numbers folded."""
    line = re.sub(r"https?://\S+?(?=[)\s]|$)", "URL", line)
    line = re.sub(r"[^\W\d_]+", "a", line)
    line = re.sub(r"\d+", "9", line)
    line = re.sub(r"(a[ ,.'-]*)+a", "a", line)
    return line[:60]


def hunks(native, mirage):
    matcher = difflib.SequenceMatcher(None, native, mirage, autojunk=False)
    for tag, i1, i2, j1, j2 in matcher.get_opcodes():
        if tag != "equal":
            yield tag, native[i1:i2], mirage[j1:j2]


def main():
    root = Path(sys.argv[1])
    show = int(sys.argv[sys.argv.index("--show") + 1]) if "--show" in sys.argv else 25
    index = json.loads((root / "pairs.json").read_text())
    by_split = collections.defaultdict(list)
    patterns = collections.defaultdict(lambda: [set(), None])
    per_page = {}
    for pair in index["pairs"]:
        native = (root / "pairs" / f"{pair['id']}.native.txt").read_text().splitlines()
        mirage = (root / "pairs" / f"{pair['id']}.mirage.txt").read_text().splitlines()
        ratio = difflib.SequenceMatcher(None, native, mirage, autojunk=False).ratio() if native or mirage else 1.0
        by_split[pair["split"]].append((1 - ratio, native == mirage, pair["native_title"] == pair["mirage_title"]))
        per_page[pair["id"]] = round(1 - ratio, 4)
        if pair["split"] != "climb":
            continue
        for tag, a, b in hunks(native, mirage):
            key = (tag, tuple(dict.fromkeys(shape(x) for x in a[:3])), tuple(dict.fromkeys(shape(x) for x in b[:3])))
            patterns[key][0].add(pair["id"])
            if patterns[key][1] is None:
                patterns[key][1] = (pair["url"], a[:3], b[:3])
    # Each run keeps its per-page distances, so `--against FILE` lists the pages a change moved most.
    if "--against" in sys.argv:
        before = json.loads(Path(sys.argv[sys.argv.index("--against") + 1]).read_text())
        moved = sorted(((per_page[k] - v, k) for k, v in before.items() if k in per_page), reverse=True)
        print("worse:", [(k, round(d, 4)) for d, k in moved[:6] if d > 0])
        print("better:", [(k, round(d, 4)) for d, k in moved[::-1][:6] if d < 0])
    (root / "per-page.json").write_text(json.dumps(per_page, indent=0))
    for split, rows in sorted(by_split.items()):
        n = len(rows)
        print(f"{split}: {n} pages, mean distance {sum(r[0] for r in rows) / n:.4f}, identical {sum(r[1] for r in rows)}, titles equal {sum(r[2] for r in rows)}")
    print(f"dropped: {index['dropped']}\n\nDifferences on the most climb pages:")
    ranked = sorted(patterns.items(), key=lambda kv: -len(kv[1][0]))[:show]
    for (tag, a, b), (pages, (url, na, mi)) in ranked:
        print(f"\n{len(pages)} pages, {tag}: native {list(a)} | mirage {list(b)}\n  e.g. {url}")
        for line in na:
            print(f"  N: {line[:150]!r}")
        for line in mi:
            print(f"  M: {line[:150]!r}")


main()
