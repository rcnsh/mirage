"""Compares what `requests` (the neutral `fetch_url`'s client, with its own headers) gets for each page with what
mirage's recorder got twice (`realism --tools user-agent`). A page counts as answered differently where the
recorder's two fetches agree and `requests`' doesn't: another status, or under 80% of the words in common on a
2xx answer (the recorder keeps no failure's body, and the tool shows a failure by its status).

    uv run --with requests==2.34.2 --with beautifulsoup4==4.15.0 python -I user_agent.py recorder.json summary.md
"""

import collections
import concurrent.futures
import json
import re
import sys

import requests
from bs4 import BeautifulSoup


def words(html):
    if not html:
        return collections.Counter()
    soup = BeautifulSoup(html, "html.parser")
    for tag in soup(["script", "style", "noscript", "template"]):
        tag.decompose()
    return collections.Counter(w.lower() for w in re.findall(r"\w+", soup.get_text(" ")))


def overlap(a, b):
    if not a and not b:
        return 1.0
    return sum((a & b).values()) / max(sum(a.values()), sum(b.values()), 1)


def fetch(url):
    try:
        r = requests.get(url, timeout=30)
        html = r.text if "html" in r.headers.get("content-type", "") else None
        return {"status": r.status_code, "html": html, "error": None}
    except requests.RequestException as e:
        return {"status": 0, "html": None, "error": type(e).__name__}


def main():
    pages = json.load(open(sys.argv[1]))
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        got = list(pool.map(lambda p: fetch(p["url"]), pages))
    counts = collections.Counter()
    rows = []
    for page, theirs in zip(pages, got):
        first, second = page["first"], page["second"]
        steady = first["status"] == second["status"] and overlap(words(first["html"]), words(second["html"])) >= 0.9
        if not steady:
            counts["recorder's two fetches differ (drift)"] += 1
            continue
        counts["steady"] += 1
        if theirs["status"] != first["status"]:
            kind = f"status {first['status']} -> {theirs['status'] or theirs['error']}"
        elif not 200 <= theirs["status"] < 300:
            kind = "same"
        else:
            share = overlap(words(first["html"]), words(theirs["html"]))
            kind = "same" if share >= 0.8 else "content differs"
        counts[kind if kind in ("same", "content differs") else "status differs"] += 1
        if kind != "same":
            rows.append(f"| {page['url']} | {kind} |")
    md = ["## User-agent check", "", f"{len(pages)} pages, one per host.", ""]
    md += [f"- {k}: {v}" for k, v in sorted(counts.items(), key=lambda kv: -kv[1])]
    md += ["", "| URL | Difference |", "|---|---|", *rows]
    open(sys.argv[2], "w").write("\n".join(md) + "\n")


main()
