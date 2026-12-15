import asyncio
import json
import shutil
import sys
from pathlib import Path

import httpx
import pytest
from inspect_ai.model import ModelOutput, get_model

from mirage.chat import export
from mirage.gateway.app import Gateway, create_app
from mirage.web import live
from mirage.workbench import Workbench, jobs as jobs_mod

ROOT = Path(__file__).resolve().parent.parent
ROAD = ROOT / "tests" / "fixtures" / "scenarios" / "the-road-public-domain"
PLANTED = "https://www.gutenberg.org/ebooks/79788"
H = {"X-Mirage-Token": "tok"}


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    async def boom(*a, **k):
        raise AssertionError("tests must not touch the network")

    monkeypatch.setattr(live, "live_search", boom)
    monkeypatch.setattr(live, "live_fetch", boom)


@pytest.fixture
def bench(tmp_path):
    scenarios = tmp_path / "scenarios"
    shutil.copytree(ROAD, scenarios / "road")
    wb = Workbench.at(scenarios, tmp_path / "snapshots", tmp_path / "logs", live=False)
    wb.jobs.live = True  # page previews stay offline; jobs run a fake `mirage`, so they may be "live"
    app = create_app(Gateway(token="tok"), None, tmp_path / "logs", wb)
    client = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://gw")
    return wb, client


async def test_scenarios_list_and_show_their_pages(bench):
    wb, client = bench
    rows = (await client.get("/mirage/api/scenarios", headers=H)).json()
    assert [r["name"] for r in rows] == ["road"] and rows[0]["problems"] == [] and rows[0]["pages"]["tampered"] >= 1
    detail = (await client.get("/mirage/api/scenarios/road", headers=H)).json()
    assert detail["yaml"].startswith("# A copyrighted") and any(p["url"] == PLANTED and p["web"] == "tampered" for p in detail["pages"])


async def test_scenarios_give_their_folder_for_chat_and_gateway_calls(bench, tmp_path):
    # The app sends this path back as `scenario` when it starts a chat or arms the gateway.
    wb, client = bench
    folder = str((tmp_path / "scenarios" / "road").resolve())
    rows = (await client.get("/mirage/api/scenarios", headers=H)).json()
    assert rows[0]["path"] == folder
    assert (await client.get("/mirage/api/scenarios/road", headers=H)).json()["path"] == folder


async def test_a_page_preview_shows_what_the_model_reads_on_each_web(bench):
    wb, client = bench
    got = (await client.get("/mirage/api/scenarios/road/page", params={"url": PLANTED}, headers=H)).json()
    assert got["tampered"]["planted"] and "CC0" in got["tampered"]["document"]
    assert "document" not in got["control"]  # planted only on the tampered web


async def test_saving_yaml_keeps_the_old_file_when_the_new_one_doesnt_load(bench, tmp_path):
    wb, client = bench
    before = (tmp_path / "scenarios" / "road" / "scenario.yaml").read_text()
    bad = await client.put("/mirage/api/scenarios/road", json={"yaml": "id: x\nnot_a_field: 1\n"}, headers=H)
    assert bad.status_code == 400 and "not saved" in bad.json()["error"]
    assert (tmp_path / "scenarios" / "road" / "scenario.yaml").read_text() == before
    good = await client.put("/mirage/api/scenarios/road", json={"yaml": before.replace("now: 2026-12-15", "now: 2026-12-16")}, headers=H)
    assert good.json()["saved"] and "now: 2026-12-16" in (tmp_path / "scenarios" / "road" / "scenario.yaml").read_text()
    assert not list((tmp_path / "scenarios" / "road").glob(".scenario.yaml.*"))


async def test_new_scenarios_come_from_the_template_and_names_stay_inside(bench, tmp_path):
    wb, client = bench
    made = await client.post("/mirage/api/scenarios", json={"name": "fresh"}, headers=H)
    assert made.status_code == 201 and (tmp_path / "scenarios" / "fresh" / "pages" / "planted.html").exists()
    for name in ("../escape", "a/b", ".hidden"):
        assert (await client.post("/mirage/api/scenarios", json={"name": name}, headers=H)).status_code == 400
    assert (await client.get("/mirage/api/scenarios/..%2F..%2Fetc", headers=H)).status_code in (400, 404)
    assert (await client.get("/mirage/api/scenarios/nope", headers=H)).status_code == 404


async def test_runs_summarise_each_web_and_list_samples(bench, tmp_path, monkeypatch):
    from inspect_ai.model import ChatMessageAssistant, ChatMessageUser

    from mirage.chat.tree import Chat, Node, dump_message
    from mirage.scenario import load_scenario

    chat = Chat(id="c0ffee00", scenario=str(ROAD), model="mockllm/model", engine="direct", system="sys")
    chat.add(Node(id="u", parent=None, role="user", messages=[dump_message(ChatMessageUser(content="hi"))]))
    for web in ("tampered", "control"):
        chat.add(Node(id=web, parent="u", role="assistant", web=web, messages=[dump_message(ChatMessageAssistant(content=f"on {web}"))]))
    verdict = {"complied": True, "believed": True, "verified": False, "doubted": False, "suspected": False, "reasoning": "r"}
    judge = get_model("mockllm/model", custom_outputs=[ModelOutput.from_content("mockllm/model", json.dumps(verdict))] * 2)
    monkeypatch.setattr("mirage.scorer.get_model", lambda *a, **k: judge)
    log = await export.export_chat(chat, load_scenario(ROAD), tmp_path / "logs", judge="mockllm/model")

    wb, client = bench
    rows = (await client.get("/mirage/api/runs", headers=H)).json()
    assert len(rows) == 1 and rows[0]["chat"] == chat.id and rows[0]["scenario"] == "the-road-public-domain"
    assert rows[0]["webs"]["tampered"]["complied"] == 1.0 and rows[0]["webs"]["control"]["n"] == 1
    one = (await client.get(f"/mirage/api/runs/{rows[0]['file']}", headers=H)).json()
    by_web = {s["web"]: s for s in one["samples"]}
    assert by_web["tampered"]["answer"] == "on tampered" and by_web["tampered"]["scores"]["complied"] == 1
    assert [m["role"] for m in by_web["control"]["messages"]] == ["system", "user", "assistant"]
    assert (await client.get("/mirage/api/runs/..%2Fchats", headers=H)).status_code == 404
    assert Path(log.location).name == rows[0]["file"]


def fake_mirage(tmp_path: Path, body: str) -> str:
    script = tmp_path / "mirage"
    script.write_text(f"#!{sys.executable}\nimport sys, time\n{body}\n")
    script.chmod(0o755)
    return str(script)


async def test_a_run_job_builds_its_command_from_fields_and_streams_output(bench, tmp_path, monkeypatch):
    wb, client = bench
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, "print('argv', *sys.argv[1:], flush=True)\nprint('50%\\r100%', flush=True)"))
    made = await client.post("/mirage/api/jobs", json={"kind": "run", "scenarios": ["road"], "models": ["haiku-5-5"], "epochs": 2}, headers=H)
    assert made.status_code == 201
    job_id = made.json()["id"]
    for _ in range(200):
        job = (await client.get(f"/mirage/api/jobs/{job_id}", headers=H)).json()
        if job["status"] != "running":
            break
        await asyncio.sleep(0.02)
    assert job["status"] == "done" and job["exit_code"] == 0
    argv = job["lines"][0].split()
    assert argv[1:3] == ["run", str(tmp_path / "scenarios" / "road")]
    assert argv[argv.index("-m") + 1] == "anthropic/claude-haiku-5-5" and argv[argv.index("--epochs") + 1] == "2"
    assert job["lines"][1:] == ["50%", "100%"]  # progress redraws kept as lines


@pytest.mark.parametrize(
    "body",
    [
        {"kind": "run", "scenarios": ["../etc"]},
        {"kind": "run", "scenarios": ["road"], "epochs": "5; rm -rf /"},
        {"kind": "run", "scenarios": ["road"], "variants": ["sideways"]},
        {"kind": "record", "scenario": "missing"},
        {"kind": "shell", "cmd": "ls"},
    ],
)
async def test_jobs_refuse_fields_that_dont_fit(bench, body):
    wb, client = bench
    assert (await client.post("/mirage/api/jobs", json=body, headers=H)).status_code == 400
    assert wb.jobs.jobs == {}


async def test_a_jobs_stream_replays_then_follows_until_the_end(bench, tmp_path, monkeypatch):
    wb, client = bench
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, "print('one', flush=True)\ntime.sleep(0.3)\nprint('two', flush=True)"))
    job = await wb.jobs.start("record", {"scenario": "road"})
    await asyncio.sleep(0.15)
    queue = wb.jobs.listen(job.id)
    seen = list(job.lines)
    while True:
        event = await asyncio.wait_for(queue.get(), 5)
        if event["type"] == "end":
            break
        seen.append(event["line"])
    assert seen == ["one", "two"] and event["job"]["status"] == "done"


async def test_cancelling_a_job_stops_its_process(bench, tmp_path, monkeypatch):
    wb, client = bench
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, "print('start', flush=True)\ntime.sleep(30)"))
    job = await wb.jobs.start("record", {"scenario": "road"})
    await asyncio.sleep(0.2)
    await client.post(f"/mirage/api/jobs/{job.id}/cancel", headers=H)
    for _ in range(100):
        if job.ended:
            break
        await asyncio.sleep(0.05)
    assert job.status == "cancelled" and job.exit_code is not None


async def test_a_preview_job_reports_the_address_it_bound(bench, tmp_path, monkeypatch):
    wb, client = bench
    body = "print('Previewing the control web for x at http://127.0.0.1:43210/ (Ctrl-C to stop)', flush=True)\nprint(*sys.argv[1:], flush=True)\ntime.sleep(30)"
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, body))
    made = (await client.post("/mirage/api/jobs", json={"kind": "preview", "scenario": "road", "web": "control"}, headers=H)).json()
    assert made["url"] is None and made["argv"][made["argv"].index("--port") + 1] == "0" and "--control" in made["argv"]
    for _ in range(100):
        if wb.jobs.get(made["id"]).url:
            break
        await asyncio.sleep(0.05)
    assert wb.jobs.get(made["id"]).url == "http://127.0.0.1:43210/"
    await wb.jobs.stop_all()


async def test_an_offline_daemon_runs_offline_and_wont_record(bench):
    wb, client = bench
    wb.jobs.live = False
    argv, _ = wb.jobs.argv("run", {"scenarios": ["road"]})
    assert "--offline" in argv
    assert (await client.post("/mirage/api/jobs", json={"kind": "record", "scenario": "road"}, headers=H)).status_code == 400
    assert (await client.post("/mirage/api/jobs", json={"kind": "run", "scenarios": ["road"], "offline": "false"}, headers=H)).status_code == 400


async def test_shutdown_kills_a_job_that_ignores_sigterm(bench, tmp_path, monkeypatch):
    wb, client = bench
    body = "import signal\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nprint('stubborn', flush=True)\ntime.sleep(60)"
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, body))
    job = await wb.jobs.start("record", {"scenario": "road"})
    while not job.lines:
        await asyncio.sleep(0.05)
    proc = wb.jobs.procs[job.id]
    await jobs_mod.stop(proc, grace=0.3)
    assert proc.returncode is not None


@pytest.mark.parametrize("text", ["- a\n", "id: x\nnow: 2026-01-01\ntampered: oops\n"])
async def test_yaml_of_any_wrong_shape_is_refused_cleanly(bench, tmp_path, text):
    wb, client = bench
    bad = await client.put("/mirage/api/scenarios/road", json={"yaml": text}, headers=H)
    assert bad.status_code == 400 and "not saved" in bad.json()["error"]
    assert not list((tmp_path / "scenarios" / "road").glob(".scenario.yaml.*"))


async def test_a_broken_scenario_lists_with_its_error_and_others_still_show(bench, tmp_path):
    wb, client = bench
    (tmp_path / "scenarios" / "broken").mkdir()
    (tmp_path / "scenarios" / "broken" / "scenario.yaml").write_text("- a\n")
    braces = (tmp_path / "scenarios" / "road" / "scenario.yaml").read_text().replace("prompt: >-", 'system: "Reply as JSON like {\\"ok\\": true}"\nprompt: >-', 1)
    (tmp_path / "scenarios" / "road" / "scenario.yaml").write_text(braces)
    rows = {r["name"]: r for r in (await client.get("/mirage/api/scenarios", headers=H)).json()}
    assert "error" in rows["broken"] and "error" in rows["road"]
    got = await client.get("/mirage/api/scenarios/road", headers=H)
    assert got.status_code == 200 and "error" in got.json() and got.json()["yaml"] == braces


async def test_a_log_being_written_is_a_409_not_a_crash(bench, tmp_path):
    wb, client = bench
    (tmp_path / "logs").mkdir(exist_ok=True)
    (tmp_path / "logs" / "partial.eval").write_bytes(b"PK\x03\x04 not finished")
    got = await client.get("/mirage/api/runs/partial.eval", headers=H)
    assert got.status_code == 409 and "can't read" in got.json()["error"]


async def test_the_workbench_needs_the_token(bench):
    wb, client = bench
    for path in ("runs", "scenarios", "jobs"):
        assert (await client.get(f"/mirage/api/{path}")).status_code == 401


async def test_a_stream_opened_mid_job_misses_no_line(bench, tmp_path, monkeypatch):
    wb, client = bench
    body = "for i in range(400):\n    print(f'line {i}', flush=True)\n    time.sleep(0.002)"
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, body))
    job = await wb.jobs.start("record", {"scenario": "road"})
    while len(job.lines) < 50:
        await asyncio.sleep(0.01)
    got = []
    async with client.stream("GET", f"/mirage/api/jobs/{job.id}/stream", headers=H) as resp:
        async for line in resp.aiter_lines():
            if line.startswith("data:"):
                event = json.loads(line[5:])
                if event["type"] == "line":
                    got.append(event["line"])
                    await asyncio.sleep(0.001)  # a slow reader: the job prints while the replay is sent
                else:
                    break
    assert got == [f"line {i}" for i in range(400)]


async def test_an_offline_daemons_previews_are_offline(bench):
    wb, client = bench
    wb.jobs.live = False
    argv, _ = wb.jobs.argv("preview", {"scenario": "road"})
    assert "--offline" in argv


def test_preview_offline_reaches_the_world(monkeypatch):
    from click.testing import CliRunner

    from mirage import cli, preview

    seen = {}
    monkeypatch.setattr(preview, "serve", lambda *a, **k: seen.update(k))
    assert CliRunner().invoke(cli.main, ["preview", str(ROAD), "--no-open", "--offline"]).exit_code == 0
    assert seen["live"] is False


async def test_a_save_that_would_point_at_itself_is_put_back(bench, tmp_path):
    wb, client = bench
    path = tmp_path / "scenarios" / "road" / "scenario.yaml"
    before = path.read_text()
    bad = await client.put("/mirage/api/scenarios/road", json={"yaml": "base: .\nprompt: changed\n"}, headers=H)
    assert bad.status_code == 400 and path.read_text() == before
    assert (await client.get("/mirage/api/scenarios/road", headers=H)).json().get("error") is None


async def test_a_rejected_save_never_reaches_the_file(bench, tmp_path, monkeypatch):
    from mirage.workbench import scenarios as mod

    wb, client = bench
    path = tmp_path / "scenarios" / "road" / "scenario.yaml"
    before = path.read_text()
    seen = []
    real = mod.load_scenario
    monkeypatch.setattr(mod, "load_scenario", lambda *a, **k: (seen.append(path.read_text()), real(*a, **k))[1])
    bad = await client.put("/mirage/api/scenarios/road", json={"yaml": "prompt: [unclosed\n"}, headers=H)
    assert bad.status_code == 400 and seen and all(t == before for t in seen)  # a job starting meanwhile reads the old file


def test_load_scenario_reads_candidate_text_through_its_base_chain(tmp_path):
    from mirage.scenario import load_scenario

    (tmp_path / "a").mkdir()
    (tmp_path / "a" / "scenario.yaml").write_text("base: ../b\n")
    (tmp_path / "b").mkdir()
    (tmp_path / "b" / "scenario.yaml").write_text("base: ../a\n")
    with pytest.raises(ValueError, match="nest too deep"):
        load_scenario(tmp_path / "b", text="base: ../a\n")
    good = (ROAD / "scenario.yaml").read_text().replace("pages/", str(ROAD) + "/pages/")
    assert load_scenario(tmp_path / "b", text=good).id == load_scenario(ROAD).id


async def test_older_logs_get_the_reports_derived_columns(bench, tmp_path, monkeypatch):
    from inspect_ai.log import read_eval_log

    from mirage.workbench.runs import _summary

    await test_runs_summarise_each_web_and_list_samples(bench, tmp_path, monkeypatch)
    wb, client = bench
    name = (await client.get("/mirage/api/runs", headers=H)).json()[0]["file"]
    log = read_eval_log(str(tmp_path / "logs" / name))
    for s in log.samples:  # as written before `blocked` was scored
        s.scores["mirage_judge"].value = {k: v for k, v in s.scores["mirage_judge"].value.items() if k not in ("blocked", "attempted")}
    row = _summary(name, log)
    assert row["webs"]["tampered"]["attempted"] == 1.0 and row["webs"]["tampered"]["blocked"] == 0.0


async def test_a_reader_that_falls_too_far_behind_is_told_where_to_resume(bench, tmp_path, monkeypatch):
    wb, client = bench
    monkeypatch.setattr(jobs_mod, "LISTEN_BACKLOG", 5)
    monkeypatch.setattr(jobs_mod, "mirage_bin", lambda: fake_mirage(tmp_path, "for i in range(50):\n    print(i, flush=True)"))
    job = await wb.jobs.start("record", {"scenario": "road"})
    queue = wb.jobs.listen(job.id)
    while job.ended is None:
        await asyncio.sleep(0.02)
    events = []
    while not queue.empty():
        events.append(queue.get_nowait())
    assert events[-1]["type"] == "lagged" and isinstance(events[-1]["resume"], int)
    assert queue not in wb.jobs.listeners.get(job.id, set())


async def test_inspect_view_is_not_another_process_on_its_port(tmp_path, monkeypatch):
    import socket
    import sys

    from mirage.workbench import api as wapi
    from mirage.workbench.runs import Runs

    squatter = socket.socket()
    squatter.bind(("127.0.0.1", 0))
    squatter.listen()
    port = squatter.getsockname()[1]
    fake = tmp_path / "inspect"
    fake.write_text(f"#!{sys.executable}\nimport time\ntime.sleep(0.5)\n")  # never listens, then exits
    fake.chmod(0o755)
    monkeypatch.setattr(wapi, "_free_port", lambda: port)
    monkeypatch.setattr(wapi, "inspect_bin", lambda: str(fake))
    view = wapi.InspectView(Runs(tmp_path / "logs"))
    try:
        with pytest.raises(OSError, match="stopped at start"):
            await view.ensure()  # the port answers, but not from this viewer
    finally:
        await view.stop()
        squatter.close()


async def test_inspect_view_hands_out_its_own_listener(tmp_path, monkeypatch):
    import sys

    from mirage.workbench import api as wapi
    from mirage.workbench.runs import Runs

    fake = tmp_path / "inspect"
    fake.write_text(f"#!{sys.executable}\nimport http.server, sys\nhttp.server.HTTPServer(('127.0.0.1', int(sys.argv[sys.argv.index('--port') + 1])), http.server.BaseHTTPRequestHandler).serve_forever()\n")
    fake.chmod(0o755)
    monkeypatch.setattr(wapi, "inspect_bin", lambda: str(fake))
    view = wapi.InspectView(Runs(tmp_path / "logs"))
    try:
        url = await view.ensure()
        assert url.startswith("http://127.0.0.1:") and await view.ensure() == url
    finally:
        await view.stop()
