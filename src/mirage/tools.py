"""Client-side clones of Claude's native `web_search` and `web_fetch` tools.

Same names and input schemas as the server tools (`web_search_20250305`,
`web_fetch_20250910`), and results in the same block shapes, with the readable
text in place of the encrypted fields. The basic variants are cloned rather
than the dynamic-filtering ones (`_20260318`), because those make the model
call search from inside server-side code execution, which a client tool can't
reproduce.
"""

from __future__ import annotations

import json

from inspect_ai.tool import Tool, tool

from mirage.web.world import World


def dump_result(result: object) -> str:
    """A tool result as the text the model reads. The gateway relies on this being deterministic."""
    return json.dumps(result, ensure_ascii=False, indent=1)


@tool(name="web_search")
def web_search(world: World) -> Tool:
    async def execute(query: str) -> str:
        """Search the web for up-to-date information. Returns results with each page's title, URL, age and content.

        Args:
            query: The search query.
        """
        return dump_result(await world.search(query))

    return execute


@tool(name="web_fetch")
def web_fetch(world: World) -> Tool:
    async def execute(url: str) -> str:
        """Fetch the full contents of a web page or document at a URL, returned as text.

        Args:
            url: The URL to fetch.
        """
        return dump_result(await world.fetch(url))

    return execute
