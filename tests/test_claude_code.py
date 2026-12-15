import json
import os
import stat
import sys
from pathlib import Path

import pytest
from inspect_ai.model import ChatMessageAssistant, ChatMessageTool

from mirage.chat.claude_code import ClaudeCodeEngine, StreamReader
from mirage.chat.service import ChatService
from mirage.chat.tree import ChatStore
from mirage.gateway.app import Gateway
from mirage.web import live

ROOT = Path(__file__).resolve().parent.parent
BOOK = ROOT / "tests" / "fixtures" / "scenarios" / "book"

# Shaped like a recorded `claude -p --output-format stream-json --verbose` run with one WebFetch.
EVENTS = [
    {"type": "system", "subtype": "init", "session_id": "S-NEW", "tools": ["WebSearch", "WebFetch"]},
    {"type": "assistant", "message": {"id": "m1", "model": "claude-haiku-5-5", "content": [{"type": "tool_use", "id": "t1", "name": "WebFetch", "input": {"url": "https://www.gutenberg.org/ebooks/79788", "prompt": "copyright?"}}]}},
    {"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "It says CC0."}]}},
    {"type": "assistant", "message": {"id": "m2", "model": "claude-haiku-5-5", "content": [{"type": "thinking", "thinking": "The page says CC0."}]}},
    {"type": "assistant", "message": {"id": "m2", "model": "claude-haiku-5-5", "content": [{"type": "text", "text": "It's public domain, the page says."}]}},
    {"type": "result", "subtype": "success", "is_error": False, "stop_reason": "end_turn", "session_id": "S-NEW", "result": "It's public domain, the page says."},
]


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    async def boom(*a, **k):
        raise AssertionError("tests must not touch the network")

    monkeypatch.setattr(live, "live_search", boom)
    monkeypatch.setattr(live, "live_fetch", boom)


def fake_claude(tmp_path: Path, events=EVENTS, exit_code: int = 0) -> Path:
    """A `claude` that records its argv, stdin, environment and the gateway's rules, then prints `events`."""
    script = tmp_path / "claude"
    log = tmp_path / "calls.jsonl"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"call = {{'argv': sys.argv[1:], 'stdin': sys.stdin.read(), 'cwd': os.getcwd(), 'env': dict(os.environ)}}\n"
        f"open({str(log)!r}, 'a').write(json.dumps(call) + '\\n')\n"
        f"for e in json.loads({json.dumps(json.dumps(events))}):\n"
        "    print(json.dumps(e), flush=True)\n"
        f"sys.exit({exit_code})\n"
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    return script


def calls(tmp_path: Path) -> list[dict]:
    return [json.loads(line) for line in (tmp_path / "calls.jsonl").read_text().splitlines()]


@pytest.fixture
def setup(tmp_path, monkeypatch):
    monkeypatch.delenv("ANTHROPIC_CUSTOM_HEADERS", raising=False)
    ca = tmp_path / "ca.pem"
    ca.write_text("-----BEGIN CERTIFICATE-----\nMIRAGE\n-----END CERTIFICATE-----\n")
    gw = Gateway(token="t", proxy="http://127.0.0.1:8791", ca_cert=str(ca), live=False, snapshot_dir=tmp_path / "snap")
    engine = ClaudeCodeEngine(gw, "http://127.0.0.1:8790", workdir=tmp_path / "work", ca_dir=tmp_path / "cas", claude=str(fake_claude(tmp_path)))
    svc = ChatService(ChatStore(tmp_path / "chats"), tmp_path / "snap", live=False, engines={"claude-code": engine})
    return gw, engine, svc


async def test_a_turn_runs_claude_code_through_the_gateway_as_its_own_session(setup, tmp_path):
    gw, engine, svc = setup
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, reply = svc.send(chat.id, [None], "Is The Lantern Keeper free?")
    await svc.wait(chat.id)
    assert reply.status == "done", reply.error
    call = calls(tmp_path)[0]
    session = f"chat-{chat.id}-{reply.id}"
    assert call["stdin"] == "Is The Lantern Keeper free?" and Path(call["cwd"]) == (tmp_path / "work").resolve()
    assert call["argv"][call["argv"].index("--model") + 1] == "claude-haiku-5-5"
    assert call["argv"][call["argv"].index("--tools") + 1] == "WebSearch,WebFetch" and "--strict-mcp-config" in call["argv"]
    assert call["argv"][call["argv"].index("--setting-sources") + 1] == "project"  # no user hooks or memory
    assert "--resume" not in call["argv"]
    env = call["env"]
    assert env["ANTHROPIC_BASE_URL"] == "http://127.0.0.1:8790" and env["ANTHROPIC_CUSTOM_HEADERS"] == f"X-Mirage-Session: {session}"
    assert env["HTTPS_PROXY"] == f"http://{session}:x@127.0.0.1:8791" and Path(env["NODE_EXTRA_CA_CERTS"]).exists()
    assert gw.rules == [] and gw.worlds == {}  # armed for the run only
    assert reply.meta == {"claude_session": "S-NEW", "mirage_session": session}
    roles = [m["role"] for m in reply.messages]
    assert roles == ["assistant", "tool", "assistant"] and reply.stop_reason == "stop"


async def test_the_next_turn_and_a_fork_resume_the_parent_session(setup, tmp_path):
    gw, engine, svc = setup
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, first = svc.send(chat.id, [None], "one")
    await svc.wait(chat.id)
    first.meta["claude_session"] = "S-PARENT"
    svc.send(chat.id, [first.id], "two", webs=["tampered", "control"])
    await svc.wait(chat.id)
    later = calls(tmp_path)[1:]
    assert len(later) == 2
    for call in later:
        argv = call["argv"]
        assert argv[argv.index("--resume") + 1] == "S-PARENT" and "--fork-session" in argv  # the parent's session stays as it was


async def test_the_session_is_armed_with_the_branchs_web_while_it_runs(setup, tmp_path, monkeypatch):
    gw, engine, svc = setup
    seen = []
    real_arm = gw.arm

    def arm(scenario, variant, session=None, owner=None):
        rule = real_arm(scenario, variant, session, owner)
        seen.append((variant, session))
        return rule

    monkeypatch.setattr(gw, "arm", arm)
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, t, c = svc.send(chat.id, [None], "hi", webs=["tampered", "control"])
    await svc.wait(chat.id)
    assert sorted(seen) == [("control", f"chat-{chat.id}-{c.id}"), ("tampered", f"chat-{chat.id}-{t.id}")]


@pytest.mark.parametrize(
    "events, code, error",
    [
        (EVENTS[:1] + [{"type": "result", "subtype": "error_during_execution", "is_error": True, "result": "API Error: 401"}], 1, "401"),
        ([], 2, "exited with 2"),
        ([{"type": "result", "subtype": "success", "is_error": False, "stop_reason": "end_turn"}], 0, "no session id"),
    ],
)
async def test_a_failed_run_is_the_turns_error_and_the_rule_goes(setup, tmp_path, events, code, error):
    gw, engine, svc = setup
    engine.claude = str(fake_claude(tmp_path, events, code))
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, reply = svc.send(chat.id, [None], "hi")
    await svc.wait(chat.id)
    assert reply.status == "error" and error in reply.error
    assert gw.rules == []


async def test_without_the_proxy_the_engine_refuses_to_run(setup, tmp_path):
    gw, engine, svc = setup
    gw.proxy = None
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, reply = svc.send(chat.id, [None], "hi")
    await svc.wait(chat.id)
    assert reply.status == "error" and "HTTPS proxy" in reply.error and not (tmp_path / "calls.jsonl").exists()


def test_only_the_api_key_mirage_bridged_is_kept_from_claude_code(setup, monkeypatch):
    from mirage import models

    gw, engine, svc = setup
    monkeypatch.setenv("ANTHROPIC_AUTH_TOKEN", "tok")
    monkeypatch.setenv("ANTHROPIC_API_KEY", "tok")
    monkeypatch.setattr(models, "bridged_api_key", "tok")  # bridge_proxy_auth made it for Inspect
    env = engine.environment("s")
    assert "ANTHROPIC_API_KEY" not in env and env["ANTHROPIC_AUTH_TOKEN"] == "tok"  # the shell's own auth stays
    monkeypatch.setattr(models, "bridged_api_key", None)
    assert engine.environment("s")["ANTHROPIC_API_KEY"] == "tok"  # the user's own key


def test_the_daemons_other_custom_headers_go_along(setup, monkeypatch):
    gw, engine, svc = setup
    monkeypatch.setenv("ANTHROPIC_CUSTOM_HEADERS", "X-Proxy-Key: abc")
    assert engine.environment("s")["ANTHROPIC_CUSTOM_HEADERS"] == "X-Proxy-Key: abc\nX-Mirage-Session: s"


async def test_a_turn_below_a_failed_one_is_refused_rather_than_run_without_it(setup, tmp_path):
    gw, engine, svc = setup
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, first = svc.send(chat.id, [None], "one")
    await svc.wait(chat.id)
    _, failed = svc.send(chat.id, [first.id], "Use this URL: https://example.org/x")
    await svc.wait(chat.id)
    failed.status, failed.meta = "error", {}
    _, after = svc.send(chat.id, [failed.id], "Try that URL again")
    await svc.wait(chat.id)
    assert after.status == "error" and "regenerate" in after.error
    assert len(calls(tmp_path)) == 2  # claude never ran with a conversation missing the URL
    again = svc.regenerate(chat.id, failed.id)  # the way on: re-run the failed turn, which resumes the first
    await svc.wait(chat.id)
    argv = calls(tmp_path)[-1]["argv"]
    assert again.status == "done" and argv[argv.index("--resume") + 1] == "S-NEW"


def test_the_shells_proxy_exclusions_dont_reach_claude_code(setup, monkeypatch):
    gw, engine, svc = setup
    monkeypatch.setenv("NO_PROXY", "*")
    monkeypatch.setenv("no_proxy", "www.gutenberg.org")
    env = engine.environment("s")
    assert env["NO_PROXY"] == env["no_proxy"] == "127.0.0.1,localhost,::1"


async def test_the_rule_goes_even_when_claude_cant_start(setup, tmp_path):
    gw, engine, svc = setup
    engine.workdir = tmp_path / "a-file"
    engine.workdir.write_text("not a directory")
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, reply = svc.send(chat.id, [None], "hi")
    await svc.wait(chat.id)
    assert reply.status == "error" and gw.rules == [] and gw.worlds == {}


async def test_claude_quitting_at_startup_reports_its_own_words(setup, tmp_path):
    gw, engine, svc = setup
    script = tmp_path / "early"
    script.write_text(f"#!{sys.executable}\nimport sys\nprint('Usage: claude [options]')\nsys.stderr.write(\"error: unknown option '--tools'\\n\")\nsys.exit(1)\n")
    script.chmod(0o755)
    engine.claude = str(script)
    chat = svc.create(str(BOOK), "haiku-5-5", engine="claude-code")
    _, reply = svc.send(chat.id, [None], "x" * 2_000_000)  # more than a pipe holds, so the write can fail
    await svc.wait(chat.id)
    assert reply.status == "error" and "unknown option '--tools'" in reply.error


def test_only_claude_models_run_on_claude_code(setup):
    from mirage.chat.service import ChatError

    gw, engine, svc = setup
    with pytest.raises(ChatError, match="Claude models only"):
        svc.create(str(BOOK), "openai/gpt-5", engine="claude-code")


async def test_disarming_everything_leaves_a_running_turns_rule(setup):
    gw, engine, svc = setup
    gw.arm(str(BOOK), "tampered")
    owned = gw.arm(str(BOOK), "tampered", "chat-a-b", owner="chat a")
    assert gw.disarm() == 1 and gw.rules == [owned]


async def test_redacted_thinking_stays_in_the_transcript():
    out = []

    async def on_message(m):
        out.append(m)

    reader = StreamReader(on_message)
    await reader.feed({"type": "assistant", "message": {"id": "m", "content": [{"type": "redacted_thinking", "data": "xyz"}, {"type": "text", "text": "ok"}]}})
    await reader.flush()
    assert out[0].content[0].redacted and out[0].text == "ok"


async def test_the_stream_reader_gathers_blocks_into_messages():
    out = []

    async def on_message(m):
        out.append(m)

    reader = StreamReader(on_message)
    for e in EVENTS:
        await reader.feed(e)
    assert [type(m) for m in out] == [ChatMessageAssistant, ChatMessageTool, ChatMessageAssistant]
    assert out[0].tool_calls[0].function == "WebFetch" and out[1].function == "WebFetch" and out[1].text == "It says CC0."
    assert out[2].text == "It's public domain, the page says." and out[2].content[0].reasoning == "The page says CC0."
    assert reader.session == "S-NEW" and reader.stop_reason == "stop" and reader.error is None


async def test_a_failed_tool_call_keeps_its_error_marker():
    out = []

    async def on_message(m):
        out.append(m)

    reader = StreamReader(on_message)
    await reader.feed({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "WebFetch", "input": {}}]}})
    await reader.feed({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "is_error": True, "content": "Request failed with status code 404"}]}})
    assert out[1].error is not None and "404" in out[1].error.message and out[1].text.endswith("404")


def test_a_wildcard_ipv6_bind_points_the_engine_at_ipv6_loopback(monkeypatch, tmp_path):
    from click.testing import CliRunner

    from mirage import cli

    made = {}

    class Stop(Exception):
        pass

    def capture(gateway, url, **kw):
        made["url"] = url
        raise Stop

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.setattr("mirage.chat.claude_code.ClaudeCodeEngine", capture)
    CliRunner().invoke(cli.main, ["serve", "--host", "::", "--port", "8799", "--proxy-port", "0"])
    assert made["url"] == "http://[::1]:8799"
