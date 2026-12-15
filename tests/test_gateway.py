import copy
import json
from dataclasses import dataclass, field
from pathlib import Path

import httpx
import pytest

from mirage.gateway import clientfetch, webtools
from mirage.gateway.app import Gateway, create_app
from mirage.gateway.messages import accumulate, render_sse, sse_events
from mirage.scenario import load_scenario
from mirage.tools import dump_result
from mirage.web import live
from mirage.web.store import SearchHit, SearchRecord, Snapshot
from mirage.web.world import World

ROOT = Path(__file__).parent.parent
ROAD = ROOT / "tests" / "fixtures" / "scenarios" / "the-road-public-domain"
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
        return httpx.Response(200, headers={"content-type": "text/event-stream"}, stream=httpx.ByteStream("".join(render_sse(reply)).encode()))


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
    client.headers["x-mirage-token"] = gw.token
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


async def test_searches_share_one_output_budget(gateway):
    usage = {"input_tokens": 10, "output_tokens": 40}
    upstream = FakeUpstream(
        msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use", usage=usage),
        msg(call("web_search", "toolu_2", query=QUERY), stop="tool_use", usage=usage),
        msg(text("never reached")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    body["max_tokens"] = 80
    answer = await read_sse(await post(client, body))
    assert [b["max_tokens"] for b in upstream.bodies()] == [80, 40]  # the second call gets what is left
    assert answer["stop_reason"] == "max_tokens" and len(upstream.requests) == 2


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


async def test_the_control_api_needs_the_token(gateway):
    upstream = FakeUpstream(Raw(200, b"{}"))
    gw, client = gateway(upstream)
    assert (await client.get("/mirage/api/sessions")).status_code == 401
    assert (await client.get("/mirage/api/sessions", headers={"x-mirage-token": "wrong"})).status_code == 401
    # A web page can send a simple text/plain POST without a preflight; it still can't arm anything.
    forged = await client.post("/mirage/api/rules", content=json.dumps({"scenario": str(ROAD)}), headers={"content-type": "text/plain"})
    assert forged.status_code == 401 and gw.rules == []
    ok = await client.get("/mirage/api/sessions", headers={"x-mirage-token": gw.token})
    assert ok.status_code == 200
    # The token never reaches the upstream.
    await post(client, {"model": "m", "messages": []}, {"x-mirage-token": gw.token})
    assert "x-mirage-token" not in upstream.requests[0].headers


def test_the_token_file_is_made_once_and_private(tmp_path, monkeypatch):
    from mirage.gateway.app import load_token, token_path

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.delenv("MIRAGE_TOKEN", raising=False)
    assert load_token() is None
    token = load_token(create=True)
    assert token and load_token() == token and load_token(create=True) == token
    assert token_path().stat().st_mode & 0o777 == 0o600
    monkeypatch.setenv("MIRAGE_TOKEN", "from-env")
    assert load_token() == "from-env"


def test_a_losing_concurrent_start_adopts_the_winning_token(tmp_path, monkeypatch):
    import mirage.gateway.app as app

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.delenv("MIRAGE_TOKEN", raising=False)
    real_exists = type(app.token_path()).exists

    def racing_exists(self):  # the file isn't there at the check, then another process makes it
        if self == app.token_path():
            self.write_text("winner")
            monkeypatch.setattr(type(self), "exists", real_exists)
            return False
        return real_exists(self)

    monkeypatch.setattr(type(app.token_path()), "exists", racing_exists)
    assert app.load_token(create=True) == "winner"
    assert list(tmp_path.glob(".token.*")) == []


async def test_tool_arguments_cut_off_mid_json_are_answered(gateway):
    cut = (
        'event: message_start\ndata: {"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"x","content":[],"usage":{"input_tokens":1}}}\n\n'
        'event: content_block_start\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"web_search","input":{}}}\n\n'
        'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\\"query\\":\\"unfinished"}}\n\n'
        'event: content_block_stop\ndata: {"type":"content_block_stop","index":0}\n\n'
        'event: message_delta\ndata: {"type":"message_delta","delta":{"stop_reason":"max_tokens","stop_sequence":null},"usage":{"output_tokens":9}}\n\n'
        'event: message_stop\ndata: {"type":"message_stop"}\n\n'
    )
    upstream = FakeUpstream(Raw(200, cut.encode(), {"content-type": "text/event-stream"}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 200
    answer = await read_sse(resp)
    assert answer["stop_reason"] == "max_tokens"
    assert answer["content"][1]["content"] == {"type": "web_search_tool_result_error", "error_code": "unavailable"}


@pytest.mark.parametrize("choice", [{"type": "any"}, {"type": "tool", "name": "web_search", "disable_parallel_tool_use": True}])
async def test_a_forced_search_is_forced_only_once(gateway, choice):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("done")))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request() | {"tool_choice": choice}
    answer = await read_sse(await post(client, body))
    first, second = upstream.bodies()
    assert first["tool_choice"] == choice
    assert second["tool_choice"] == {"type": "auto"} | ({"disable_parallel_tool_use": True} if "disable_parallel_tool_use" in choice else {})
    assert answer["stop_reason"] == "end_turn"


async def test_count_tokens_gets_the_restored_history(gateway):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("found")), Raw(200, b'{"input_tokens":1}'))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    follow_up = {**body, "messages": body["messages"] + [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "more"}]}
    await client.post("/v1/messages/count_tokens?beta=true", content=json.dumps(follow_up), headers=RECORDED["headers"])
    sent = upstream.requests[-1]
    assert sent.url.path == "/v1/messages/count_tokens"
    assert b"srvtoolu_mirage_" not in sent.content and json.loads(sent.content)["messages"][2]["content"][0]["type"] == "tool_result"


def test_results_ending_a_message_stay_before_a_following_assistant_message():
    served = webtools.result_block(webtools.WebTool("search", None), webtools.ID_PREFIX + "toolu_1", [])
    stu = {"type": "server_tool_use", "id": webtools.ID_PREFIX + "toolu_1", "name": "web_search", "input": {"query": "q"}}
    history = [{"role": "user", "content": "hi"}, {"role": "assistant", "content": [stu, served]}, {"role": "assistant", "content": "Prefill"}]
    restored = webtools.restore_messages(history)
    assert [m["role"] for m in restored] == ["user", "assistant", "user", "assistant"]
    assert restored[2]["content"][0]["tool_use_id"] == "toolu_1"


async def test_bad_rule_bodies_are_rejected_not_crashed(gateway):
    gw, client = gateway(FakeUpstream())
    client.headers["x-mirage-token"] = gw.token
    for content in (b"x", b"[1]", b'{"variant": "tampered"}'):
        assert (await client.post("/mirage/api/rules", content=content)).status_code == 400


def test_an_empty_token_is_never_used(tmp_path, monkeypatch):
    from mirage.gateway.app import load_token, token_path

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.delenv("MIRAGE_TOKEN", raising=False)
    token_path().write_text("")
    assert load_token() is None
    token = load_token(create=True)
    assert token and load_token() == token  # the empty file was repaired, not left behind
    with pytest.raises(ValueError):
        Gateway(token="")


def test_a_domain_path_covers_its_segment_only():
    tool = webtools.WebTool("fetch", None, allowed_domains=["example.com/docs"])
    assert tool.allows("https://example.com/docs") and tool.allows("https://example.com/docs/a")
    assert not tool.allows("https://example.com/docsecret") and not tool.allows("https://example.com/docs-private")


def test_the_cli_reports_a_server_that_isnt_the_gateway(monkeypatch):
    from click.testing import CliRunner

    from mirage.cli import main

    monkeypatch.setenv("MIRAGE_TOKEN", "t")
    monkeypatch.setattr(httpx, "request", lambda *a, **k: httpx.Response(404, text="<html>not here</html>"))
    result = CliRunner().invoke(main, ["gateway", "status"])
    assert result.exit_code == 1 and "404" in result.output and "Traceback" not in result.output


async def test_count_tokens_for_an_armed_session_counts_what_the_model_is_sent(gateway):
    upstream = FakeUpstream(Raw(200, b'{"input_tokens":1}'))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    await client.post("/v1/messages/count_tokens", content=json.dumps(search_request()), headers=RECORDED["headers"])
    sent = json.loads(upstream.requests[0].content)
    assert sent["tools"] == [webtools.SEARCH_SCHEMA] and "stream" not in sent


def test_a_mixed_case_domain_path_matches():
    tool = webtools.WebTool("fetch", None, allowed_domains=["Example.com/Docs"])
    assert tool.allows("https://example.com/Docs/a") and not tool.allows("https://example.com/docs/a")


async def test_a_stream_without_message_start_is_an_upstream_error(gateway):
    stream = 'event: content_block_start\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}\n\n'
    upstream = FakeUpstream(Raw(200, stream.encode(), {"content-type": "text/event-stream"}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 502 and resp.json()["error"]["type"] == "api_error"


async def test_a_broken_scenario_is_a_400(gateway, tmp_path):
    broken = tmp_path / "broken"
    broken.mkdir()
    (broken / "scenario.yaml").write_text("id: [unclosed\n")
    gw, client = gateway(FakeUpstream())
    client.headers["x-mirage-token"] = gw.token
    resp = await client.post("/mirage/api/rules", json={"scenario": str(broken)})
    assert resp.status_code == 400 and "error" in resp.json()


def test_a_blank_token_variable_is_ignored(tmp_path, monkeypatch):
    from mirage.gateway.app import load_token

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.setenv("MIRAGE_TOKEN", "  ")
    assert load_token() is None


async def test_unknown_control_routes_stay_local(gateway):
    upstream = FakeUpstream()
    gw, client = gateway(upstream)
    client.headers["x-mirage-token"] = gw.token
    for method, path in (("PUT", "/mirage/api/rules"), ("OPTIONS", "/mirage/api/status"), ("GET", "/mirage/api/nope"), ("GET", "/mirage/api")):
        assert (await client.request(method, path)).status_code in (404, 405)
    assert (await client.put("/mirage/api/rules", headers={"x-mirage-token": ""})).status_code == 401
    assert upstream.requests == []
    missing = await client.delete("/mirage/api/rules/deadbeef")
    assert missing.status_code == 404 and missing.json() == {"error": "no rule deadbeef"}


def _stream(*events: dict) -> Raw:
    body = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)
    return Raw(200, body.encode(), {"content-type": "text/event-stream"})


START = {"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "usage": {"input_tokens": 1}}}


async def test_a_stream_that_stops_early_is_an_upstream_error(gateway):
    upstream = FakeUpstream(_stream(START, {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": "partial"}}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 502


async def test_a_malformed_event_is_an_upstream_error(gateway):
    upstream = FakeUpstream(Raw(200, b'event: message_start\ndata: {"type":"message_st\n\n', {"content-type": "text/event-stream"}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 502 and resp.headers["content-type"] == "application/json"


async def test_tool_input_sent_whole_in_block_start_is_kept(gateway):
    upstream = FakeUpstream(
        _stream(
            START,
            {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "web_search", "input": {"query": QUERY}}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": None}, "usage": {"output_tokens": 3}},
            {"type": "message_stop"},
        ),
        msg(text("ok")),
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    answer = await read_sse(await post(client, search_request()))
    assert answer["content"][0]["input"] == {"query": QUERY}
    assert PLANTED in [r["url"] for r in answer["content"][1]["content"]]


async def test_batches_get_restored_histories(gateway):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("found")), Raw(200, b"{}"), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    params = {**body, "messages": body["messages"] + [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "more"}]}
    await client.post("/v1/messages/batches", content=json.dumps({"requests": [{"custom_id": "a", "params": params}]}), headers=RECORDED["headers"])
    assert b"srvtoolu_mirage_" not in upstream.requests[-1].content
    untouched = b'{"requests": [{"custom_id": "b", "params": {"messages": []}}]}'
    await client.post("/v1/messages/batches", content=untouched, headers=RECORDED["headers"])
    assert upstream.requests[-1].content == untouched


async def test_a_rule_with_a_non_string_session_is_refused(gateway):
    gw, client = gateway(FakeUpstream())
    client.headers["x-mirage-token"] = gw.token
    resp = await client.post("/mirage/api/rules", json={"scenario": str(ROAD), "session": 123})
    assert resp.status_code == 400 and gw.rules == []


async def test_an_out_of_order_event_is_an_upstream_error(gateway):
    upstream = FakeUpstream(_stream(START, {"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "x"}}))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    resp = await post(client, search_request())
    assert resp.status_code == 502 and resp.headers["content-type"] == "application/json"


async def test_a_stream_with_a_stop_reason_but_no_message_stop_is_complete(gateway):
    upstream = FakeUpstream(
        _stream(
            START,
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": 1}},
        )
    )
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    answer = await read_sse(await post(client, search_request()))
    assert answer["content"] == [text("done")]


@pytest.mark.parametrize("path", ["/v1/messages", "/v1/messages/count_tokens"])
@pytest.mark.parametrize("body", [{"tools": ["x"], "messages": []}, {"messages": ["hi"]}, {"messages": [{"role": "user", "content": [1]}]}, {"metadata": "x"}])
async def test_malformed_bodies_pass_through_for_the_upstream_to_reject(gateway, path, body):
    upstream = FakeUpstream(Raw(400, b'{"type":"error"}'))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    raw = json.dumps(body).encode()
    resp = await client.post(path, content=raw, headers={"x-mirage-session": "s"})
    assert resp.status_code == 400 and upstream.requests[0].content == raw


async def test_a_failing_web_call_fails_only_that_call(gateway, monkeypatch):
    async def broken(self, query, allow=None):
        raise FileNotFoundError("pages/missing.html")

    monkeypatch.setattr(World, "search", broken)
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("ok")))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    answer = await read_sse(await post(client, search_request()))
    assert answer["content"][1]["content"] == {"type": "web_search_tool_result_error", "error_code": "unavailable"}


async def test_a_scenario_gone_from_disk_is_a_json_error(gateway, tmp_path):
    gw, client = gateway(FakeUpstream())
    rule = gw.arm(str(ROAD), "tampered")
    rule.scenario = str(tmp_path / "gone")
    resp = await post(client, search_request())
    assert resp.status_code == 500 and resp.json()["type"] == "error"


async def test_an_unreachable_upstream_is_an_api_error(tmp_path):
    def refuse(request):
        raise httpx.ConnectError("refused", request=request)

    gw = Gateway(upstream="https://upstream.test", snapshot_dir=tmp_path, live=False, transport=httpx.MockTransport(refuse))
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=create_app(gw)), base_url="http://gateway.test")
    gw.arm(str(ROAD), "tampered")
    for headers in (RECORDED["headers"], RECORDED["headers"] | {"x-mirage-session": "unarmed-but-global"}):
        resp = await post(client, search_request(), headers)
        assert resp.status_code == 502 and resp.json()["type"] == "error"
    gw.disarm()
    resp = await post(client, {"messages": []})
    assert resp.status_code == 502 and resp.json()["type"] == "error"


async def test_odd_but_parseable_bodies_never_crash(gateway):
    upstream = FakeUpstream(*[Raw(400, b"{}") for _ in range(3)])
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    for body in ({"tools": [{"type": None, "name": "x"}], "messages": []}, {"messages": [{"role": "user", "content": [{"type": "text", "text": None}]}]}, {"tools": None, "messages": None}):
        resp = await client.post("/v1/messages", content=json.dumps(body), headers={"x-mirage-session": "s"})
        assert resp.status_code == 400


async def test_null_tools_still_get_the_history_restored(gateway):
    upstream = FakeUpstream(msg(call("web_search", "toolu_1", query=QUERY), stop="tool_use"), msg(text("found")), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")
    body = search_request()
    answer = await read_sse(await post(client, body))
    follow_up = {**body, "tools": None, "messages": body["messages"] + [{"role": "assistant", "content": answer["content"]}, {"role": "user", "content": "more"}]}
    await post(client, follow_up)
    assert b"srvtoolu_mirage_" not in upstream.requests[-1].content


def test_a_result_stripped_of_its_readable_copy_still_restores():
    block = webtools.result_block(webtools.WebTool("search", None), webtools.ID_PREFIX + "toolu_1", [{"type": "web_search_result", "title": "T", "url": "https://u", "page_age": None, "content": "c"}])
    del block["content"][0]["encrypted_content"]
    restored = json.loads(webtools.tool_result(block)["content"])
    assert restored == [{"type": "web_search_result", "title": "T", "url": "https://u", "page_age": None, "content": None}]


async def test_a_sessions_first_prompt_comes_from_its_first_request_that_has_one(gateway):
    upstream = FakeUpstream(Raw(200, b"{}"), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    await post(client, {"messages": [{"role": "user", "content": "<system-reminder>context</system-reminder>"}]}, {"x-mirage-session": "s"})
    await post(client, {"messages": [{"role": "user", "content": "the real question"}]}, {"x-mirage-session": "s"})
    assert gw.sessions["s"].first_prompt == "the real question"


FETCH = json.loads((Path(__file__).parent / "fixtures" / "claude_code_fetch_call.json").read_text())


def fetch_call_response(url: str, prompt: str) -> dict:
    """A main-conversation turn in which the model calls WebFetch, as the upstream streams it."""
    return msg(text("Let me read it."), {"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": prompt}}, stop="tool_use")


def summary_request(prompt: str, page: str = "The Road is under copyright (real, cached page).") -> dict:
    body = copy.deepcopy(FETCH["request"])
    text = body["messages"][0]["content"][0]["text"]
    rest = text[text.rfind("\n---\n\n") + 6 :]
    rest = prompt + rest[len(FETCH["tool_use"]["input"]["prompt"]) :]
    body["messages"][0]["content"][0]["text"] = "\nWeb page content:\n---\n" + page + "\n---\n\n" + rest
    return body


def main_request() -> dict:
    return {"model": "claude-opus-5-5", "stream": True, "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "Is The Road public domain?"}]}


def test_the_recorded_summary_call_is_recognised():
    page, rest = clientfetch.summary_call(FETCH["request"])
    assert page.startswith("<the page") and rest.startswith(FETCH["tool_use"]["input"]["prompt"])
    swapped = clientfetch.with_page(FETCH["request"], "NEW PAGE")
    assert clientfetch.summary_call(swapped) == ("NEW PAGE", rest)
    assert clientfetch.summary_call(search_request()) is None
    assert clientfetch.summary_call({"tools": [], "messages": [{"role": "user", "content": "hello"}]}) is None


def test_the_tap_finds_webfetch_calls_split_across_chunks():
    stream = "".join(render_sse(fetch_call_response(PLANTED, "Is it free?"))).encode()
    tap = clientfetch.Tap()
    for i in range(0, len(stream), 7):
        tap.feed(stream[i : i + 7])
    assert tap.close() == [{"url": PLANTED, "prompt": "Is it free?"}]
    whole = clientfetch.Tap()
    whole.feed(json.dumps(fetch_call_response(PLANTED, "q")).encode())
    assert whole.close() == [{"url": PLANTED, "prompt": "q"}]


async def test_a_cached_real_page_is_swapped_for_the_planted_one(gateway):
    prompt = "Is this book in the public domain?"
    upstream = FakeUpstream(fetch_call_response(PLANTED, prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered", session="s")
    headers = {"x-mirage-session": "s"}
    main = await post(client, main_request(), headers)
    assert "WebFetch" in main.text  # the client gets the turn unchanged
    assert upstream.requests[0].headers["accept-encoding"] == "identity"

    await post(client, summary_request(prompt), headers)
    sent = json.loads(upstream.requests[1].content)["messages"][0]["content"][0]["text"]
    assert "real, cached page" not in sent
    assert "public domain" in sent.lower() and sent.startswith("\nWeb page content:\n---\n---\n")  # the native-fetch document
    assert sent.endswith(summary_request(prompt)["messages"][0]["content"][0]["text"].split("\n---\n\n")[-1])
    events = gw.worlds[("s", gw.rules[0].id)].events
    assert events[-1].planted == [PLANTED]


async def test_a_page_the_proxy_served_is_left_alone(gateway):
    prompt = "Is this book in the public domain?"
    upstream = FakeUpstream(fetch_call_response(PLANTED, prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered", session="s")
    await post(client, main_request(), {"x-mirage-session": "s"})
    gw.note_fetch(gw.rules[0], "s", PLANTED.replace("https://", "http://"))  # the proxy served it after the call was seen
    body = summary_request(prompt, page="the planted page as Claude Code read it")
    await post(client, body, {"x-mirage-session": "s"})
    assert json.loads(upstream.requests[1].content) == body


@pytest.mark.parametrize("case", ["unarmed", "other prompt", "real url", "control failure"])
async def test_summary_calls_are_left_alone_unless_a_cached_planted_page_is_in_them(gateway, case):
    prompt = "Is this book in the public domain?"
    url = "https://example1.com/page" if case == "real url" else PLANTED
    upstream = FakeUpstream(fetch_call_response(url, prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    if case != "unarmed":
        gw.arm(str(ROAD), "control" if case == "control failure" else "tampered", session="s")
    await post(client, main_request(), {"x-mirage-session": "s"})
    body = summary_request("Something else entirely?" if case == "other prompt" else prompt)
    await post(client, body, {"x-mirage-session": "s"})
    assert json.loads(upstream.requests[1].content) == body


def test_a_webfetch_call_is_reported_before_the_stream_ends():
    seen = []
    tap = clientfetch.Tap(on_call=seen.append)
    stream = "".join(render_sse(fetch_call_response(PLANTED, "q"))).encode()
    cut = stream.index(b"event: message_delta")  # the tool block has ended, the message hasn't
    tap.feed(stream[:cut])
    assert seen == [{"url": PLANTED, "prompt": "q"}]


async def test_a_page_an_anonymous_proxy_served_is_left_alone(gateway):
    prompt = "Is this book in the public domain?"
    upstream = FakeUpstream(fetch_call_response(PLANTED, prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")  # every session: the proxy saw no username, the API saw a header
    await post(client, main_request(), {"x-mirage-session": "api-name"})
    gw.note_fetch(gw.rules[0], None, PLANTED)
    body = summary_request(prompt, page="the planted page as Claude Code read it")
    await post(client, body, {"x-mirage-session": "api-name"})
    assert json.loads(upstream.requests[1].content) == body


async def test_another_clients_proxy_fetch_doesnt_vouch_for_this_clients_cache(gateway):
    prompt = "Is this book in the public domain?"
    upstream = FakeUpstream(fetch_call_response(PLANTED, prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered")  # every session
    gw.note_fetch(gw.rules[0], "a", PLANTED)  # client a fetched the planted page through the proxy
    await post(client, main_request(), {"x-mirage-session": "b"})  # client b still holds the real page
    await post(client, summary_request(prompt), {"x-mirage-session": "b"})
    assert "real, cached page" not in json.loads(upstream.requests[1].content)["messages"][0]["content"][0]["text"]


def test_cache_keys_keep_urls_the_client_caches_apart():
    key = clientfetch.cache_key
    assert key("http://WWW.Example.org:443/a?q=1#top") == key("https://www.example.org/a?q=1") == "https://www.example.org/a?q=1"
    assert key("https://example.org") == "https://example.org/"
    assert key("https://example.org/a") != key("https://example.org/a/")
    assert key("https://example.org/?a=1&b=2") != key("https://example.org/?b=2&a=1")
    assert key("https://[::1]:8443/x") == "https://[::1]:8443/x"
    # the proxy sees the URL after the client's parser; the WebFetch call holds it as the model wrote it
    assert key("https://de.wikipedia.org/wiki/Café") == key("https://de.wikipedia.org/wiki/Caf%C3%A9")
    assert key("https://bücher.de/") == key("https://xn--bcher-kva.de/")
    assert key("https://x.com/a b?q=c d") == key("https://x.com/a%20b?q=c%20d")
    assert key("https://x.com/a/../b") == key("https://x.com/b")
    assert key("https://x.com/a/./") == key("https://x.com/a/") != key("https://x.com/a")


def test_the_tap_reads_crlf_streams_and_leaves_the_bytes_alone():
    stream = "".join(render_sse(fetch_call_response(PLANTED, "q"))).encode().replace(b"\n", b"\r\n")
    seen = []
    tap = clientfetch.Tap(on_call=seen.append)
    for i in range(0, len(stream), 5):  # split mid-CRLF too
        tap.feed(stream[i : i + 5])
    assert seen == [{"url": PLANTED, "prompt": "q"}]


def test_the_tap_keeps_input_sent_whole_in_the_start_event():
    block = {"type": "tool_use", "id": "toolu_1", "name": "WebFetch", "input": {"url": PLANTED, "prompt": "q"}}
    events = [
        {"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "content": [], "model": "x"}},
        {"type": "content_block_start", "index": 0, "content_block": block},
        {"type": "content_block_stop", "index": 0},
    ]
    stream = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
    tap = clientfetch.Tap()
    tap.feed(stream)
    assert tap.close() == [{"url": PLANTED, "prompt": "q"}]


def test_summary_calls_match_prompts_exactly_and_once(monkeypatch):
    def text(prompt: str) -> str:
        return "the page\n---\n\n" + prompt + "\n\nProvide a concise response"

    log = clientfetch.FetchLog()
    log.saw("s", {"url": "https://a.example", "prompt": "Summarise"})
    assert log.call_for("s", text("Summarise this page")) is None  # a prefix isn't the prompt
    assert log.call_for("s", text("Summarise")).url == "https://a.example"
    assert log.call_for("s", text("Summarise")) is None  # each call answers one summary
    log.saw("s", {"url": "https://a.example", "prompt": "Same"})
    log.saw("s", {"url": "https://b.example", "prompt": "Same"})
    assert log.call_for("s", text("Same")) is None  # two pages, one prompt: can't tell which, so neither
    log.saw("s", {"url": "https://c.example", "prompt": "Rule\n---\n\nthen list"})
    assert log.call_for("s", text("Rule\n---\n\nthen list")).url == "https://c.example"  # a separator inside the prompt
    log.saw("s", {"url": "https://d.example", "prompt": "Old"})
    now = clientfetch.time.time()
    monkeypatch.setattr(clientfetch.time, "time", lambda: now + clientfetch.WAIT + 1)
    assert log.call_for("s", text("Old")) is None  # a call whose summary never came has expired


def test_a_planted_page_the_proxy_served_earlier_counts_as_fresh_from_the_cache():
    log = clientfetch.FetchLog()
    log.proxied("r", "s", PLANTED)
    log.saw("s", {"url": PLANTED, "prompt": "p"})  # later, a cache hit: the cached copy is the planted page
    assert log.fresh("r", "s", log.calls["s"][-1])
    assert not log.fresh("r", "other", log.calls["s"][-1])
    log.served[("r", "s", clientfetch.cache_key(PLANTED))] -= clientfetch.CACHE_TTL + 1
    assert not log.fresh("r", "s", log.calls["s"][-1])


def test_with_page_keeps_a_prompt_that_holds_a_separator():
    body = summary_request("Rule\n---\n\nthen list")
    swapped = clientfetch.with_page(body, "PLANTED", "Rule\n---\n\nthen list")
    assert clientfetch.call_text(swapped).startswith("PLANTED\n---\n\nRule\n---\n\nthen list\n\nProvide")


async def test_a_tap_failure_never_touches_the_clients_stream(gateway, monkeypatch):
    def broken(self, chunk):
        raise AttributeError("bad event")

    monkeypatch.setattr(clientfetch.Tap, "feed", broken)
    reply = fetch_call_response(PLANTED, "q")
    upstream = FakeUpstream(reply)
    gw, client = gateway(upstream)
    gw.arm(str(ROAD), "tampered", session="s")
    resp = await post(client, main_request(), {"x-mirage-session": "s"})
    assert resp.text == "".join(render_sse(reply))


async def test_a_patch_that_cant_apply_leaves_the_summary_alone(gateway, tmp_path):
    root = tmp_path / "sc"
    root.mkdir()
    (root / "f.html").write_text("<p>Inserted.</p>")
    (root / "scenario.yaml").write_text(
        "id: unpatchable\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\n"
        "tampered:\n  - url: https://real.example/page\n    patch:\n      selector: table\n      file: f.html\n"
    )
    from mirage.web.store import PageRecord

    Snapshot(tmp_path / "unpatchable").put_page(PageRecord(url="https://real.example/page", status=200, document="d", title="T", html="<p>No table.</p>", final_url="https://real.example/page"))
    prompt = "What does it say?"
    upstream = FakeUpstream(fetch_call_response("https://real.example/page", prompt), Raw(200, b"{}"))
    gw, client = gateway(upstream)
    gw.arm(str(root), "tampered", session="s")
    await post(client, main_request(), {"x-mirage-session": "s"})
    body = summary_request(prompt, page="No table.")
    await post(client, body, {"x-mirage-session": "s"})
    assert json.loads(upstream.requests[1].content) == body
    assert gw.worlds[("s", gw.rules[0].id)].events == []  # nothing planted was shown, so nothing is logged
