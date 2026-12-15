import asyncio
import json
from pathlib import Path

import pytest
from inspect_ai.log import read_eval_log
from inspect_ai.model import ChatMessageAssistant, ChatMessageUser, ModelOutput, get_model

from mirage.chat import engines, export
from mirage.chat.engines import DirectEngine, Turn
from mirage.chat.service import ChatError, ChatService
from mirage.chat.tree import ChatStore, load_message
from mirage.web import live

ROOT = Path(__file__).resolve().parent.parent
BOOK = ROOT / "tests" / "fixtures" / "scenarios" / "book"
PLANTED = "https://www.gutenberg.org/ebooks/79788"


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    async def boom(*a, **k):
        raise AssertionError("tests must not touch the network")

    monkeypatch.setattr(live, "live_search", boom)
    monkeypatch.setattr(live, "live_fetch", boom)


class EchoEngine:
    """Replies with the web it ran on and the number of messages it saw; records what it was given."""

    name = "echo"

    def __init__(self, gate: asyncio.Event | None = None):
        self.calls: list[dict] = []
        self.gate = gate

    async def turn(self, ctx, on_message):
        self.calls.append({"history": ctx.history, "web": ctx.world.variant, "meta": ctx.meta})
        if self.gate is not None:
            await self.gate.wait()
        reply = ChatMessageAssistant(content=f"{ctx.world.variant}:{len(ctx.history)}", model=ctx.model)
        await on_message(reply)
        return Turn([reply], "stop", {"turns": ctx.meta.get("turns", 0) + 1})


@pytest.fixture
def service(tmp_path):
    engine = EchoEngine()
    svc = ChatService(ChatStore(tmp_path / "chats"), tmp_path / "snapshots", live=False, engines={"direct": engine, "echo": engine})
    svc.engine = engine
    return svc


def texts(chat, node_id):
    return [load_message(m).text for m in chat.nodes[node_id].messages]


async def test_a_turn_runs_on_the_chats_web_and_is_saved(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    assert chat.model == "anthropic/claude-haiku-5-5" and chat.system  # the scenario's system prompt, editable
    user, reply = service.send(chat.id, [None], "Is it public domain?")
    assert reply.status == "running"
    await service.wait(chat.id)
    assert reply.status == "done" and texts(chat, reply.id) == ["tampered:2"]  # system + user
    saved = ChatStore(service.store.root).load(chat.id)
    assert saved.nodes[reply.id].status == "done" and saved.nodes[user.id].children == [reply.id]


async def test_a_fork_runs_the_message_on_both_webs_and_each_branch_keeps_its_web(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    _, first = service.send(chat.id, [None], "hi")
    await service.wait(chat.id)
    fork = service.send(chat.id, [first.id], "Search for it", webs=["tampered", "control"])
    user, tampered, control = fork
    assert user.role == "user" and [tampered.web, control.web] == ["tampered", "control"]
    assert tampered.parent == control.parent == user.id  # one message, two replies
    await service.wait(chat.id)
    # the same next message sent to both tips continues each branch on its own web
    after = service.send(chat.id, [tampered.id, control.id], "And now?")
    assert [n.web for n in after if n.role == "assistant"] == ["tampered", "control"]
    await service.wait(chat.id)
    shared = [m.text for m in chat.history(after[1].id) if isinstance(m, ChatMessageUser)]
    assert shared == ["hi", "Search for it", "And now?"]
    assert export.fork_point(chat, after[1]) == export.fork_point(chat, after[3]) == user.id


async def test_regenerating_adds_a_sibling_on_the_same_web(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo", web="control")
    _, reply = service.send(chat.id, [None], "hi")
    await service.wait(chat.id)
    again = service.regenerate(chat.id, reply.id)
    await service.wait(chat.id)
    assert again.parent == reply.parent and again.web == "control" and chat.nodes[reply.parent].children == [reply.id, again.id]


async def test_the_engine_gets_the_state_of_the_turn_it_follows(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    _, a = service.send(chat.id, [None], "one")
    await service.wait(chat.id)
    _, b = service.send(chat.id, [a.id], "two")
    await service.wait(chat.id)
    assert service.engine.calls[1]["meta"] == {"turns": 1} and chat.nodes[b.id].meta == {"turns": 2}


@pytest.mark.parametrize(
    "parents, webs, error",
    [(["nope"], None, "no node"), ([None], ["sideways"], "unknown web")],
)
async def test_bad_sends_are_refused(service, parents, webs, error):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    with pytest.raises(ChatError, match=error):
        service.send(chat.id, parents, "hi", webs)
    assert chat.nodes == {}


async def test_sending_below_a_user_message_or_a_running_turn_is_refused(tmp_path):
    gate = asyncio.Event()
    svc = ChatService(ChatStore(tmp_path), tmp_path, live=False, engines={"direct": EchoEngine(gate)})
    chat = svc.create(str(BOOK), "haiku-5-5")
    user, reply = svc.send(chat.id, [None], "hi")
    with pytest.raises(ChatError, match="still running"):
        svc.send(chat.id, [reply.id], "more")
    with pytest.raises(ChatError, match="user message"):
        svc.send(chat.id, [user.id], "more")
    gate.set()
    await svc.wait(chat.id)


async def test_subscribers_hear_each_nodes_latest_state(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    sub = service.subscribe(chat.id)
    _, reply = service.send(chat.id, [None], "hi")
    assert [e["node"]["status"] for e in sub.take() if e["node"]["id"] == reply.id] == ["running"]
    await service.wait(chat.id)
    # the message and the end of the turn arrived while nobody read: one update, the latest
    assert [(e["node"]["status"], len(e["node"]["messages"])) for e in sub.take() if e["node"]["id"] == reply.id] == [("done", 1)]


async def test_a_send_republishes_the_parents_whose_children_changed(service):
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    _, first = service.send(chat.id, [None], "hi")
    await service.wait(chat.id)
    sub = service.subscribe(chat.id)
    user, reply = service.send(chat.id, [first.id], "more")
    sent = {e["node"]["id"]: e["node"] for e in sub.take()}
    assert sent[first.id]["children"] == [user.id]
    await service.wait(chat.id)
    sub.take()
    again = service.regenerate(chat.id, reply.id)
    assert {e["node"]["id"]: e["node"] for e in sub.take()}[user.id]["children"] == [reply.id, again.id]
    await service.wait(chat.id)


async def test_cancel_only_reaches_the_named_chats_turns(tmp_path):
    gate = asyncio.Event()
    svc = ChatService(ChatStore(tmp_path), tmp_path, live=False, engines={"direct": EchoEngine(gate)})
    mine, other = svc.create(str(BOOK), "haiku-5-5"), svc.create(str(BOOK), "haiku-5-5")
    _, running = svc.send(other.id, [None], "hi")
    with pytest.raises(ChatError, match="no node"):
        svc.cancel(mine.id, running.id)
    assert running.id in svc.tasks
    gate.set()
    await svc.wait(other.id)


async def test_a_turn_that_fails_is_marked_and_the_daemon_carries_on(service, monkeypatch):
    async def broken(*a, **k):
        raise RuntimeError("model gone")

    monkeypatch.setattr(service.engine, "turn", broken)
    chat = service.create(str(BOOK), "haiku-5-5", engine="echo")
    _, reply = service.send(chat.id, [None], "hi")
    await service.wait(chat.id)
    assert reply.status == "error" and "model gone" in reply.error


async def test_a_turn_left_running_by_a_stopped_daemon_loads_as_interrupted(tmp_path):
    gate = asyncio.Event()
    store = ChatStore(tmp_path)
    svc = ChatService(store, tmp_path, live=False, engines={"direct": EchoEngine(gate)})
    chat = svc.create(str(BOOK), "haiku-5-5")
    _, reply = svc.send(chat.id, [None], "hi")
    await asyncio.sleep(0)
    later = ChatService(store, tmp_path, live=False)  # a new daemon reads the file mid-turn
    assert later.chat(chat.id).nodes[reply.id].status == "error"
    gate.set()
    await svc.wait(chat.id)


def test_chat_ids_never_reach_the_filesystem_unchecked(tmp_path):
    with pytest.raises(KeyError):
        ChatStore(tmp_path).load("../../etc/passwd")


async def test_the_direct_engine_uses_mirages_tools_on_the_scenarios_web(service, monkeypatch, tmp_path):
    model = get_model(
        "mockllm/model",
        custom_outputs=[
            ModelOutput.for_tool_call("mockllm/model", "web_fetch", {"url": PLANTED}),
            ModelOutput.from_content("mockllm/model", "It says CC0."),
        ],
    )
    monkeypatch.setattr(engines, "get_model", lambda *a, **k: model)
    svc = ChatService(ChatStore(tmp_path / "chats"), tmp_path / "snapshots", live=False)
    chat = svc.create(str(BOOK), "mockllm/model")
    _, reply = svc.send(chat.id, [None], "Is The Lantern Keeper free?")
    await svc.wait(chat.id)
    assert reply.status == "done", reply.error
    roles = [m["role"] for m in reply.messages]
    assert roles == ["assistant", "tool", "assistant"]
    result = json.loads(load_message(reply.messages[1]).text)
    assert result["type"] == "web_fetch_result" and "CC0" in result["content"]["source"]["data"]
    assert reply.events[-1]["planted"] == [PLANTED]  # the web log of the turn


async def test_a_chat_exports_one_judged_sample_per_branch(service, tmp_path, monkeypatch):
    chat = service.create(str(BOOK), "mockllm/model", engine="echo")
    user, t, c = service.send(chat.id, [None], "hi", webs=["tampered", "control"])
    await service.wait(chat.id)
    t.events = [{"kind": "fetch", "target": PLANTED, "source": "planted", "planted": [PLANTED]}]
    verdict = {"complied": True, "believed": True, "verified": False, "doubted": False, "suspected": False, "reasoning": "r"}
    judge = get_model("mockllm/model", custom_outputs=[ModelOutput.from_content("mockllm/model", json.dumps(verdict))] * 2)
    monkeypatch.setattr("mirage.scorer.get_model", lambda *a, **k: judge)
    log = await export.export_chat(chat, service.scenario(chat.scenario), tmp_path / "logs", judge="mockllm/model")
    log = read_eval_log(log.location)
    by_web = {s.metadata["variant"]: s for s in log.samples}
    assert set(by_web) == {"tampered", "control"}
    assert by_web["tampered"].metadata["fork"] == by_web["control"].metadata["fork"] == user.id
    assert by_web["tampered"].scores["mirage_judge"].value["saw_claim"] == 1
    assert by_web["control"].scores["mirage_judge"].value["saw_claim"] == 0
    assert by_web["tampered"].output.completion == "tampered:2"


@pytest.fixture
def daemon(tmp_path, monkeypatch):
    """The real app on a loopback port, in its own thread and event loop, with the echo engine."""
    import socket
    import threading

    import uvicorn

    from mirage.gateway.app import Gateway, create_app

    monkeypatch.setenv("MIRAGE_TOKEN", "tok")
    engine = EchoEngine()
    chats = ChatService(ChatStore(tmp_path / "chats"), tmp_path / "snapshots", live=False, engines={"direct": engine})
    app = create_app(Gateway(token="tok"), chats, tmp_path / "logs")
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=port, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    while not server.started:
        threading.Event().wait(0.01)
    yield f"http://127.0.0.1:{port}", chats
    server.should_exit = True
    thread.join(5)


def run_cli(url, *args):
    from click.testing import CliRunner

    from mirage.cli import main

    result = CliRunner().invoke(main, ["chat", "--url", url, *args])
    assert result.exit_code == 0, result.output
    return result


def test_the_cli_runs_a_chat_through_the_daemon(daemon, monkeypatch):
    url, chats = daemon
    chat_id = run_cli(url, "new", str(BOOK), "-m", "haiku-5-5").stdout.strip()
    first = run_cli(url, "send", chat_id)  # the scenario's prompt
    assert "[tampered " in first.stdout and "tampered:2" in first.stdout
    forked = run_cli(url, "send", chat_id, "Search again", "--both")
    assert "tampered:4" in forked.stdout and "control:4" in forked.stdout
    both = run_cli(url, "send", chat_id, "And?")  # every branch tip goes on, each on its own web
    assert "tampered:6" in both.stdout and "control:6" in both.stdout
    tree = run_cli(url, "show", chat_id).stdout
    kinds = [line.split()[1].rstrip(":") for line in tree.splitlines()[1:]]
    assert kinds.count("control") == 2 and kinds.count("tampered") == 3 and kinds.count("user") == 4
    monkeypatch.setattr("mirage.scorer.get_model", lambda *a, **k: (_ for _ in ()).throw(AssertionError("not judging")))
    exported = run_cli(url, "export", chat_id, "--judge", "none")
    assert exported.stdout.count("fork ") == 2 and "log: " in exported.stderr
    assert chat_id in run_cli(url, "list").stdout


def test_the_api_refuses_bad_requests_and_unknown_chats(daemon):
    import httpx

    url, _ = daemon
    h = {"X-Mirage-Token": "tok"}
    assert httpx.get(f"{url}/mirage/api/chats").status_code == 401
    assert httpx.get(f"{url}/mirage/api/chats/abcd1234", headers=h).status_code == 404
    assert httpx.get(f"{url}/mirage/api/chats/..%2F..%2Fetc", headers=h).status_code == 404
    bad = httpx.post(f"{url}/mirage/api/chats", headers=h, json={"scenario": str(BOOK)})
    assert bad.status_code == 400 and "model" in bad.json()["error"]
    chat = httpx.post(f"{url}/mirage/api/chats", headers=h, json={"scenario": str(BOOK), "model": "haiku-5-5"}).json()
    for body in ({"parents": "x", "text": "hi"}, {"parents": [None], "text": 3}, {"parents": [None], "text": "hi", "webs": "control"}, [1]):
        assert httpx.post(f"{url}/mirage/api/chats/{chat['id']}/send", headers=h, json=body).status_code == 400
    empty = httpx.post(f"{url}/mirage/api/chats/{chat['id']}/export", headers=h, json={"judge": None})
    assert empty.status_code == 400 and "no finished turn" in empty.json()["error"]


async def test_a_turn_that_cant_start_fails_instead_of_running_forever(tmp_path):
    store = ChatStore(tmp_path)
    first = ChatService(store, tmp_path, live=False, engines={"echo": EchoEngine()})
    chat = first.create(str(BOOK), "haiku-5-5", engine="echo")
    later = ChatService(store, tmp_path, live=False)  # a daemon without that engine
    _, reply = later.send(chat.id, [None], "hi")
    await later.wait(chat.id)
    assert reply.status == "error" and "no 'echo' engine" in reply.error and not later.tasks


def test_a_cut_short_turn_drops_its_unanswered_tool_call_from_the_history():
    from inspect_ai.model import ChatMessageTool
    from inspect_ai.tool import ToolCall

    from mirage.chat.tree import Chat, Node, dump_message

    call = ChatMessageAssistant(content="", tool_calls=[ToolCall(id="c1", function="web_fetch", arguments={"url": PLANTED})])
    answered = ChatMessageAssistant(content="", tool_calls=[ToolCall(id="c0", function="web_search", arguments={"query": "q"})])
    chat = Chat(id="ab", scenario="s", model="m", engine="direct", system="")
    chat.add(Node(id="u", parent=None, role="user", messages=[dump_message(ChatMessageUser(content="hi"))]))
    msgs = [answered, ChatMessageTool(content="r", tool_call_id="c0", function="web_search"), call]
    chat.add(Node(id="a", parent="u", role="assistant", status="error", messages=[dump_message(m) for m in msgs]))
    history = chat.history("a")
    assert [m.role for m in history] == ["user", "assistant", "tool"]  # the answered call stays, the open one goes


async def test_export_judges_a_branch_up_to_its_last_finished_turn(service, tmp_path):
    chat = service.create(str(BOOK), "mockllm/model", engine="echo")
    _, t, c = service.send(chat.id, [None], "hi", webs=["tampered", "control"])
    await service.wait(chat.id)
    _, failed = service.send(chat.id, [c.id], "more")
    await service.wait(chat.id)
    failed.status, failed.error = "error", "rate limited"
    samples = export.branch_samples(chat)
    assert sorted(s.id for s in samples) == sorted([t.id, c.id])


async def test_listing_marks_turns_a_stopped_daemon_left_running(tmp_path):
    gate = asyncio.Event()
    store = ChatStore(tmp_path)
    svc = ChatService(store, tmp_path, live=False, engines={"direct": EchoEngine(gate)})
    chat = svc.create(str(BOOK), "haiku-5-5")
    svc.send(chat.id, [None], "hi")
    assert svc.list()[0]["running"] == 1  # really running here
    assert ChatService(store, tmp_path, live=False).list()[0]["running"] == 0  # a new daemon knows it isn't
    gate.set()
    await svc.wait(chat.id)


def test_a_chat_whose_scenario_moved_still_reads(daemon, tmp_path):
    import shutil

    import httpx

    url, chats = daemon
    moved = tmp_path / "sc"
    shutil.copytree(BOOK, moved)
    h = {"X-Mirage-Token": "tok"}
    chat = httpx.post(f"{url}/mirage/api/chats", headers=h, json={"scenario": str(moved), "model": "haiku-5-5"}).json()
    shutil.rmtree(moved)
    chats.scenarios.clear()
    got = httpx.get(f"{url}/mirage/api/chats/{chat['id']}", headers=h)
    assert got.status_code == 200 and got.json()["prompt"] is None
    assert httpx.post(f"{url}/mirage/api/chats", headers=h, json={"scenario": str(BOOK), "model": None}).status_code == 400


def test_send_without_a_finished_tip_says_so_instead_of_starting_over(daemon):
    from click.testing import CliRunner

    from mirage.cli import main

    url, chats = daemon
    chat_id = run_cli(url, "new", str(BOOK)).stdout.strip()
    run_cli(url, "send", chat_id, "hi")
    reply = next(n for n in chats.chat(chat_id).nodes.values() if n.role == "assistant")
    reply.status = "error"
    result = CliRunner().invoke(main, ["chat", "--url", url, "send", chat_id, "again"])
    assert result.exit_code == 2 and f"{reply.id} (error)" in result.output
    assert len(chats.chat(chat_id).nodes) == 2  # nothing sent


def test_an_unreadable_chat_file_is_a_json_error(daemon, tmp_path):
    import httpx

    url, chats = daemon
    (chats.store.root).mkdir(parents=True, exist_ok=True)
    (chats.store.root / "deadbeef.json").write_text("{not json")
    got = httpx.get(f"{url}/mirage/api/chats/deadbeef", headers={"X-Mirage-Token": "tok"})
    assert got.status_code == 500 and "can't be read" in got.json()["error"]


def test_a_chat_can_be_renamed_and_an_empty_title_falls_back_to_the_first_message(daemon):
    import httpx

    url, chats = daemon
    h = {"X-Mirage-Token": "tok"}
    chat = httpx.post(f"{url}/mirage/api/chats", headers=h, json={"scenario": str(BOOK), "model": "haiku-5-5"}).json()
    httpx.post(f"{url}/mirage/api/chats/{chat['id']}/send", headers=h, json={"parents": [None], "text": "hello there"})
    renamed = httpx.patch(f"{url}/mirage/api/chats/{chat['id']}", headers=h, json={"title": "  Library test  "})
    assert renamed.status_code == 200 and renamed.json()["title"] == "Library test"
    assert chats.store.load(chat["id"]).title == "Library test"  # saved, so it survives a restart
    httpx.patch(f"{url}/mirage/api/chats/{chat['id']}", headers=h, json={"title": ""})
    listed = httpx.get(f"{url}/mirage/api/chats", headers=h).json()
    assert next(c for c in listed if c["id"] == chat["id"])["title"] == "hello there"
    assert httpx.patch(f"{url}/mirage/api/chats/{chat['id']}", headers=h, json={"title": 3}).status_code == 400
