"""The real tools' side of the neutral profile's realism check (`realism.rs --tools neutral` runs this through `uv`).

Each line of the pairs file is a page or a search with what mirage's clone answered. The real tool answers the
same call through LangGraph's `ToolNode`, as an agent's model would read it:

- `fetch_url` is deepagents' own function (its `tools.py`, loaded as a file), given the recorded answer (its
  status, reason phrase and text) in place of the request it would make, since its guard against private
  addresses refuses a local server and turns environment proxies off.
- `brave_search` is `langchain_community`'s `BraveSearch`, given Brave's recorded results in place of its request,
  then asked again live where `BRAVE_API_KEY` is set.

The last line printed is the summary as JSON; every pair that differs goes to the diffs file.
"""

import http.client
import importlib.util
import json
import os
import sys
import warnings

warnings.simplefilter("ignore")

import requests  # noqa: E402
from langchain_community.tools import BraveSearch  # noqa: E402
from langchain_core.messages import AIMessage  # noqa: E402
from langchain_core.tools import BaseTool  # noqa: E402
from langchain_core.tools import tool as as_tool  # noqa: E402
from langchain_core.utils.function_calling import convert_to_openai_tool  # noqa: E402
from langgraph.graph import END, START, MessagesState, StateGraph  # noqa: E402
from langgraph.prebuilt import ToolNode  # noqa: E402

tools_py, pairs_path, diffs_path = sys.argv[1:4]

spec = importlib.util.spec_from_file_location("deepagents_tools", tools_py)
deepagents = importlib.util.module_from_spec(spec)
spec.loader.exec_module(deepagents)
fetch = deepagents.fetch_url if isinstance(deepagents.fetch_url, BaseTool) else as_tool(deepagents.fetch_url)
search = BraveSearch.from_api_key(api_key=os.environ.get("BRAVE_API_KEY") or "replayed")

# A bare `ToolNode.invoke` wants a graph's runtime config, so it runs as a graph's one node.
graph = StateGraph(MessagesState)
graph.add_node("tools", ToolNode([fetch, search]))
graph.add_edge(START, "tools")
graph.add_edge("tools", END)
agent = graph.compile()


def call(name, args):
    asked = {"name": name, "args": args, "id": "call_1", "type": "tool_call"}
    try:
        return agent.invoke({"messages": [AIMessage(content="", tool_calls=[asked])]})["messages"][-1].content
    except Exception as e:  # noqa: BLE001  the difference is the finding
        return f"RAISED {type(e).__name__}: {e}"


page = {}


def recorded_page(url, *, timeout):  # noqa: ARG001
    response = requests.Response()
    response.status_code = page["status"]
    response.reason = page.get("reason") or http.client.responses.get(page["status"], "")
    # The bytes as the site sent them: in the charset its header named, else UTF-8, after any byte-order mark.
    # A recording made before the header was kept reads as UTF-8.
    header, body = page.get("header"), ("\ufeff" if page.get("bom") else "") + page["body"]
    response.encoding = "utf-8"
    response._content = body.encode("utf-8")  # noqa: SLF001
    if header is not None:
        response.headers["content-type"] = header
        response.encoding = requests.utils.get_encoding_from_headers(response.headers)
        named = requests.utils._parse_content_type_header(header)[1].get("charset")  # noqa: SLF001
        if isinstance(named, str):
            try:
                response._content = body.encode(named)  # noqa: SLF001
            except (LookupError, UnicodeEncodeError):
                pass
    response.url = requests.Request("GET", page.get("final_url") or deepagents._canonical_target(url)[0]).prepare().url  # noqa: SLF001
    # As the function this stands in for ends.
    response.raise_for_status()
    return response


deepagents._fetch_with_redirects = recorded_page  # noqa: SLF001


class Recorded:
    status_code, ok = 200, True

    def __init__(self, results):
        self.results = results

    def json(self):
        return {"web": {"results": self.results}}

    def raise_for_status(self):
        pass


def first_difference(a, b):
    at = next((i for i in range(min(len(a), len(b))) if a[i] != b[i]), min(len(a), len(b)))
    return {"at": at, "real": a[max(0, at - 80) : at + 80], "mirage": b[max(0, at - 80) : at + 80]}


rows = [json.loads(line) for line in open(pairs_path, encoding="utf-8")]
summary = {"fetch": [0, 0], "text": [0, 0], "unread": [0, 0], "failure": [0, 0], "search": [0, 0], "live": [0, 0], "live_differences": []}
live_get = requests.get
with open(diffs_path, "w", encoding="utf-8") as diffs:

    def compare(kind, row, real):
        mirage = row["mirage"] or ""
        summary[kind][1] += 1
        if real == mirage:
            summary[kind][0] += 1
            return True
        diffs.write(json.dumps({"kind": kind, "of": row.get("url") or row.get("query"), **first_difference(real, mirage)}) + "\n")
        return False

    for row in rows:
        if row["kind"] != "search":
            page = row
            compare(row["kind"], row, call("fetch_url", {"url": row["url"]}))
        else:
            requests.get = lambda url, row=row, **kwargs: Recorded(row["raw"])  # noqa: ARG005
            compare("search", row, call("brave_search", {"query": row["query"]}))
    requests.get = live_get
    if os.environ.get("BRAVE_API_KEY"):
        for row in (row for row in rows if row["kind"] == "search"):
            real = call("brave_search", {"query": row["query"]})
            if compare("live", row, real) or real.startswith("RAISED"):
                continue
            a, b = json.loads(real), json.loads(row["mirage"])
            summary["live_differences"].append(
                {
                    "query": row["query"],
                    "results": [len(a), len(b)],
                    "same_links_in_order": [r["link"] for r in a] == [r["link"] for r in b],
                    "identical_results": sum(r in b for r in a),
                }
            )

summary["tools"] = [convert_to_openai_tool(tool)["function"] for tool in (search, fetch)]
print(json.dumps(summary))
