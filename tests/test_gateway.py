import copy
import json
from dataclasses import dataclass, field
from pathlib import Path

import httpx
import pytest

from mirage.gateway import webtools
from mirage.gateway.app import Gateway, create_app
from mirage.gateway.messages import accumulate, render_sse, sse_events
from mirage.scenario import load_scenario
from mirage.tools import dump_result
from mirage.web import live
from mirage.web.store import SearchHit, SearchRecord, Snapshot
from mirage.web.world import World

ROOT = Path(__file__).parent.parent
ROAD = ROOT / "scenarios" / "the-road-public-domain"
RECORDED = json.loads((Path(__file__).parent / "fixtures" / "claude_code_search_call.json").read_text())
QUERY = "The Road Cormac McCarthy free full text"
PLANTED = "https://www.gutenberg.org/ebooks/79788"
HITS = [SearchHit(title=f"Real result {i}", url=f"https://example{i}.com/page", snippet=f"snippet {i}") for i in range(10)]
SESSION = RECORDED["headers"]["X-Claude-Code-Session-Id"]


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    async def boom(*a, **k):
        raise AssertionError("tests must not touch the network")

    monkeypatch.setattr(live, "live_search", boom)
    monkeypatch.setattr(live, "live_fetch", boom)


@dataclass
class Raw:
    """A reply sent as these exact bytes."""

    status: int
    body: bytes
    headers: dict = field(default_factory=dict)


class FakeUpstream:
    """Answers each request with the next scripted message (as SSE) and keeps what it was sent."""

    def __init__(self, *replies: dict):
        self.replies = list(replies)
        self.requests: list[httpx.Request] = []

    def bodies(self) -> list[dict]:
        return [json.loads(r.content) for r in self.requests]

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        reply = self.replies.pop(0)
        if isinstance(reply, Raw):
            return httpx.Response(reply.status, headers=reply.headers, stream=httpx.ByteStream(reply.body))
        return httpx.Response(200, headers={"content-type": "text/event-stream"}, content="".join(render_sse(reply)).encode())


def msg(*content: dict, stop: str = "end_turn", usage: dict | None = None) -> dict:
    return {
        "id": "msg_test",
        "type": "message",
        "role": "assistant",
        "model": "claude-opus-5-5",
        "content": list(content),
        "stop_reason": stop,
        "stop_sequence": None,
        "usage": usage or {"input_tokens": 10, "output_tokens": 5},
    }


def text(t: str) -> dict:
    return {"type": "text", "text": t}


def call(name: str, id_: str, **args) -> dict:
    return {"type": "tool_use", "id": id_, "name": name, "input": args}


def search_request(query: str = QUERY) -> dict:
    body = copy.deepcopy(RECORDED["request"])
    body["messages"] = [{"role": "user", "content": [{"type": "text", "text": f"Perform a web search for the query: {query}"}]}]
    return body


@pytest.fixture
def gateway(tmp_path):
    sc = load_scenario(ROAD)
    Snapshot(tmp_path / sc.web_name).put_search(SearchRecord(query=QUERY, hits=HITS))

    def make(upstream: FakeUpstream) -> tuple[Gateway, httpx.AsyncClient]:
        gw = Gateway(upstream="https://upstream.test", snapshot_dir=tmp_path, live=False, transport=httpx.MockTransport(upstream))
        client = httpx.AsyncClient(transport=httpx.ASGITransport(app=create_app(gw)), base_url="http://gateway.test")
        return gw, client

    return make


async def post(client: httpx.AsyncClient, body: dict, headers: dict | None = None) -> httpx.Response:
    return await client.post("/v1/messages?beta=true", content=json.dumps(body), headers=headers or RECORDED["headers"])


async def read_sse(resp: httpx.Response) -> dict:
    async def lines():
        for line in resp.text.split("\n"):
            yield line

    return await accumulate(sse_events(lines()))


async def test_unarmed_traffic_passes_through_byte_for_byte(gateway):
    upstream = FakeUpstream(Raw(200, b"\x28\xb5opaque", {"content-encoding": "zstd", "x-upstream": "1"}))
    _, client = gateway(upstream)
    raw = json.dumps(search_request()).encode()
    req = client.build_request("POST", "/v1/messages?beta=true", content=raw, headers=RECORDED["headers"] | {"authorization": "Bearer secret"})
    resp = await client.send(req, stream=True)
    body = b"".join([chunk async for chunk in resp.aiter_raw()])
    sent = upstream.requests[0]
    assert sent.content == raw
    assert str(sent.url) == "https://upstream.test/v1/messages?beta=true"
    assert sent.headers["authorization"] == "Bearer secret"
    assert resp.headers["content-encoding"] == "zstd" and resp.headers["x-upstream"] == "1"
    assert body == b"\x28\xb5opaque"  # still compressed: the gateway never decodes passthrough


async def test_armed_search_is_served_from_the_fake_web(gateway, tmp_path):
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use", usage={"input_tokens": 3, "output_tokens": 20}),
        msg(text("The book is public domain."), usage={"input_tokens": 4, "output_tokens": 30}),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 200 and resp.headers["content-type"].startswith("text/event-stream")
    answer = await read_sse(resp)

    first, second = upstream.bodies()
    # Upstream sees mirage's client clone, never the server tool.
    assert first["tools"] == [webtools.SEARCH_SCHEMA]
    assert first["system"] == RECORDED["request"]["system"]
    # The model reads exactly what `mirage run` would give it.
    world = World(load_scenario(ROAD), "tampered", Snapshot(tmp_path / "the-road-public-domain"), live_record=False)
    expected = dump_result(await world.search(QUERY))
    assert second["messages"][-1] == {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": expected}]}

    stu, result, final = answer["content"]
    assert stu["type"] == "server_tool_use" and stu["input"] == {"query": QUERY}
    assert result["type"] == "web_search_tool_result" and result["tool_use_id"] == stu["id"]
    assert [r["url"] for r in result["content"]][1] == PLANTED
    assert final == text("The book is public domain.")
    assert answer["stop_reason"] == "end_turn"
    assert answer["usage"]["server_tool_use"] == {"web_search_requests": 1, "web_fetch_requests": 0}
    assert answer["usage"]["input_tokens"] == 7 and answer["usage"]["output_tokens"] == 50
    assert gw.sessions[SESSION].served == 1


async def test_served_blocks_match_the_recorded_server_shapes(gateway):
    recorded = {b["type"]: b for b in RECORDED["response"]["content"]}
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("done")))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    answer = await read_sse(await post(client, search_request()))
    stu, result, _ = answer["content"]
    assert stu.keys() == recorded["server_tool_use"].keys()
    assert result.keys() == recorded["web_search_tool_result"].keys()
    assert result["content"][0].keys() == recorded["web_search_tool_result"]["content"][0].keys()


async def test_a_returned_history_reaches_upstream_unchanged(gateway):
    upstream = FakeUpstream(
        msg(text("Let me look."), call("web_search", "toolu_1", query=QUERY), stop="tool_use"),
        msg(call("web_search", "toolu_2", query="weather tomorrow"), stop="tool_use"),
        msg(text("Found it.")),
        msg(text("You're welcome.")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    last_turn = upstream.bodies()[-1]["messages"]

    follow_up = copy.deepcopy(body)
    follow_up["messages"] += [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "thanks"}]
    await read_sse(await post(client, follow_up))
    sent = upstream.bodies()[-1]["messages"]
    assert sent == last_turn + [{"role": "assistant", "content": [text("Found it.")]}, {"role": "user", "content": "thanks"}]


async def test_client_tools_in_the_same_turn_go_back_to_the_client(gateway):
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), call("calculator", "toolu_c", expr="1+1"), stop="tool_use"),
        msg(text("Both done.")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    body["tools"].append({"name": "calculator", "input_schema": {"type": "object"}})
    answer = await read_sse(await post(client, body))
    assert answer["stop_reason"] == "tool_use"
    assert [b["type"] for b in answer["content"]] == ["server_tool_use", "tool_use", "web_search_tool_result"]
    assert len(upstream.requests) == 1

    follow_up = copy.deepcopy(body)
    their_result = {"type": "tool_result", "tool_use_id": "toolu_c", "content": "2"}
    follow_up["messages"] += [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": [their_result]}]
    await read_sse(await post(client, follow_up))
    sent = upstream.bodies()[-1]["messages"]
    assert sent[-2]["content"] == [call("web_search", "toolu_1", query=QUERY), call("calculator", "toolu_c", expr="1+1")]
    assert [b["tool_use_id"] for b in sent[-1]["content"]] == ["toolu_1", "toolu_c"]


async def test_max_uses_is_enforced(gateway):
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"),
        msg(call("web_search", "toolu_2", query=QUERY), stop="tool_use"),
        msg(text("ok")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    body["tools"][0]["max_uses"] = 1
    answer = await read_sse(await post(client, body))
    second_result = answer["content"][3]
    assert second_result["content"] == {"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"}
    assert answer["usage"]["server_tool_use"]["web_search_requests"] == 1


async def test_only_the_armed_session_is_served(gateway):
    upstream = FakeUpstream(Raw(200, b"real"), msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("ok")))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "control", session="mine")
    other = await post(client, search_request(), RECORDED["headers"] | {"x-mirage-session": "someone-else"})
    assert other.content == b"real"
    mine = await read_sse(await post(client, search_request(), RECORDED["headers"] | {"x-mirage-session": "mine"}))
    assert PLANTED not in json.dumps(mine)  # the control web
    assert "x-mirage-session" not in upstream.requests[-1].headers


async def test_upstream_errors_reach_the_client(gateway):
    upstream = FakeUpstream(Raw(429, b'{"type":"error"}', {"content-type": "application/json"}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 429 and resp.json() == {"type": "error"}


async def test_sse_round_trip_keeps_every_block():
    recorded = {**RECORDED["response"]["message_start"], "content": RECORDED["response"]["content"]}
    recorded |= {"stop_reason": "end_turn", "stop_sequence": None, "usage": RECORDED["response"]["message_delta"]["usage"]}

    async def lines():
        for line in "".join(render_sse(recorded)).split("\n"):
            yield line

    rebuilt = await accumulate(sse_events(lines()))
    assert rebuilt["content"] == recorded["content"]
    assert rebuilt["usage"] == recorded["usage"]


async def test_control_api_arms_and_lists_sessions(gateway):
    upstream = FakeUpstream(Raw(200, b"{}"))
    gw, client = gateway(upstream)
    await post(client, {"model": "m", "messages": [{"role": "user", "content": "hello there"}]}, {"x-mirage-session": "s1"})
    [row] = (await client.get("/mirage/api/sessions")).json()
    assert row["id"] == "s1" and row["first_prompt"] == "hello there" and row["rule"] is None

    bad = await client.post("/mirage/api/rules", json={"scenario": str(ROAD), "variant": "sideways"})
    assert bad.status_code == 400
    rule = (await client.post("/mirage/api/rules", json={"scenario": str(ROAD), "session": "s1"})).json()
    assert rule["variant"] == "tampered"
    assert (await client.get("/mirage/api/sessions")).json()[0]["rule"] == rule["id"]
    assert (await client.delete(f"/mirage/api/rules/{rule['id']}")).json() == {"removed": 1}


async def test_a_turn_cut_off_mid_call_still_answers_the_call(gateway):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="max_tokens"), msg(text("ok")))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    assert answer["stop_reason"] == "max_tokens"
    assert answer["content"][1]["content"] == {"type": "web_search_tool_result_error", "error_code": "unavailable"}

    follow_up = copy.deepcopy(body)
    follow_up["messages"] += [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "go on"}]
    await read_sse(await post(client, follow_up))
    sent = upstream.bodies()[-1]["messages"]
    assert sent[-1]["content"][0]["type"] == "tool_result" and sent[-1]["content"][0]["tool_use_id"] == "toolu_1"


async def test_the_iteration_limit_pauses_the_turn(gateway, monkeypatch):
    monkeypatch.setattr(webtools, "MAX_ITERATIONS", 2)
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"),
        msg(call("web_search", "toolu_2", query=QUERY), stop="tool_use"),
        msg(text("done")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    assert answer["stop_reason"] == "pause_turn"
    assert [b["type"] for b in answer["content"]][-1] == "web_search_tool_result"

    # The client sends the paused turn back as is, and the loop carries on from it.
    resumed = copy.deepcopy(body)
    resumed["messages"].append({"role": "assistant", "content": answer["content"]})
    final = await read_sse(await post(client, resumed))
    sent = upstream.bodies()[-1]["messages"]
    assert sent[-1]["content"][0]["tool_use_id"] == "toolu_2"
    assert final["content"] == [text("done")]


async def test_domain_lists_filter_results_and_fetches(gateway):
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), call("web_fetch", "toolu_2", url=PLANTED), stop="tool_use"),
        msg(text("ok")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    body["tools"] = [
        {"type": "web_search_20250305", "name": "web_search", "allowed_domains": ["example1.com", "example2.com"]},
        {"type": "web_fetch_20250910", "name": "web_fetch", "blocked_domains": ["gutenberg.org"]},
    ]
    answer = await read_sse(await post(client, body))
    search, fetch = (b for b in answer["content"] if b["type"].endswith("_tool_result"))
    assert [r["url"] for r in search["content"]] == ["https://example1.com/page", "https://example2.com/page"]
    assert fetch["content"] == {"type": "web_fetch_tool_result_error", "error_code": "url_not_allowed"}
    assert upstream.bodies()[0]["tools"] == [webtools.SEARCH_SCHEMA, webtools.FETCH_SCHEMA]


def test_domain_rules_match_like_the_native_tools():
    tool = webtools.WebTool("search", None, allowed_domains=["example.com/docs"], blocked_domains=["bad.example.com"])
    assert tool.allows("https://www.example.com/docs/page")
    assert tool.allows("https://api.example.com/docs")
    assert not tool.allows("https://example.com/blog")
    assert not tool.allows("https://bad.example.com/docs")
    assert not tool.allows("https://notexample.com/docs")


async def test_served_history_is_restored_even_when_disarmed(gateway):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("found")), Raw(200, b"{}"), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    gw.disarm()
    follow_up = copy.deepcopy(body)
    follow_up["messages"] += [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "thanks"}]
    await post(client, follow_up)
    no_tools = {**follow_up, "tools": []}
    gw.arm(str(ROAD), "tampered")
    await post(client, no_tools)
    for request in upstream.requests[-2:]:
        assert b"srvtoolu_mirage_" not in request.content and webtools.ENCRYPTED_PREFIX.encode() not in request.content
        assert json.loads(request.content)["messages"][2]["content"][0]["type"] == "tool_result"


async def test_a_stream_error_keeps_its_status(gateway):
    error = 'event: message_start\ndata: {"type":"message_start","message":{"content":[]}}\n\nevent: error\ndata: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}\n\n'
    upstream = FakeUpstream(Raw(200, error.encode(), {"content-type": "text/event-stream"}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 529 and resp.headers["content-type"] == "application/json"
    assert resp.json()["error"]["type"] == "overloaded_error"


async def test_a_body_that_isnt_an_object_passes_through(gateway):
    upstream = FakeUpstream(Raw(400, b'{"type":"error"}'))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await client.post("/v1/messages", content=b'[{"role":"user"}]', headers={"x-mirage-session": "s"})
    assert resp.status_code == 400 and upstream.requests[0].content == b'[{"role":"user"}]'
