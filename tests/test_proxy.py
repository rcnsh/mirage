import base64
from pathlib import Path

import pytest
from mitmproxy.test import tflow, tutils

from mirage.gateway.app import Gateway
from mirage.gateway.proxy import WebProxy, session_from_proxy_auth
from mirage.web import live
from mirage.web.world import World

ROAD = Path(__file__).parent / "fixtures" / "scenarios" / "the-road-public-domain"
PLANTED_HOST, PLANTED_PATH = "www.gutenberg.org", "/ebooks/79788"


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    async def boom(*a, **k):
        raise AssertionError("tests must not touch the network")

    monkeypatch.setattr(live, "live_search", boom)
    monkeypatch.setattr(live, "live_fetch", boom)


def auth(user: str) -> str:
    return "Basic " + base64.b64encode(f"{user}:x".encode()).decode()


@pytest.mark.parametrize(
    ("header", "session"),
    [(auth("abc"), "abc"), (auth("a%20b"), "a b"), (auth("mirage"), None), (auth(""), None), ("Basic !!!", None), ("Bearer t", None), (None, None)],
)
def test_the_session_comes_from_the_proxy_username(header, session):
    assert session_from_proxy_auth(header) == session


def flow(path: str = PLANTED_PATH, host: str = PLANTED_HOST, method: str = "GET", headers: dict | None = None):
    f = tflow.tflow(req=tutils.treq(host=host, port=443, scheme=b"https", authority=host.encode(), path=path.encode(), method=method.encode()))
    f.request.headers.clear()
    for k, v in (headers or {}).items():
        f.request.headers[k] = v
    return f


def connect(proxy: WebProxy, request_flow, user: str | None) -> None:
    c = tflow.tflow(req=tutils.treq(method=b"CONNECT", host=PLANTED_HOST, port=443, path=b"", authority=b"www.gutenberg.org:443"))
    c.client_conn = request_flow.client_conn
    if user is not None:
        c.request.headers["proxy-authorization"] = auth(user)
    proxy.http_connect(c)


@pytest.fixture
def gateway(tmp_path):
    return Gateway(upstream="https://upstream.test", snapshot_dir=tmp_path, live=False)


async def test_an_armed_session_gets_the_planted_page(gateway):
    gateway.arm(str(ROAD), "tampered", session="s1")
    proxy = WebProxy(gateway)
    f = flow()
    connect(proxy, f, "s1")
    await proxy.request(f)
    assert f.response.status_code == 200 and f.response.headers["content-type"].startswith("text/html")
    assert b"The Road" in f.response.content and b"MIRAGE PLANTED PAGE" not in f.response.content
    events = gateway.worlds[("s1", gateway.rules[0].id)].events
    assert events[-1].planted == [f.request.pretty_url]
    assert gateway.fetches.served  # recorded, so the fetch summary for it is left alone


async def test_other_sessions_and_other_pages_reach_the_real_web(gateway):
    gateway.arm(str(ROAD), "tampered", session="s1")
    proxy = WebProxy(gateway)
    for user, host, path in (("other", PLANTED_HOST, PLANTED_PATH), (None, PLANTED_HOST, PLANTED_PATH), ("s1", "example.com", "/")):
        f = flow(path, host)
        connect(proxy, f, user)
        await proxy.request(f)
        assert f.response is None


async def test_a_rule_for_every_session_covers_anonymous_fetches(gateway):
    gateway.arm(str(ROAD), "control")
    proxy = WebProxy(gateway)
    f = flow()
    connect(proxy, f, None)
    await proxy.request(f)
    assert f.response.status_code == 404  # planted only on the tampered web


async def test_plain_http_requests_carry_their_own_credentials(gateway):
    gateway.arm(str(ROAD), "tampered", session="s1")
    proxy = WebProxy(gateway)
    f = flow(headers={"proxy-authorization": auth("s1")})
    await proxy.request(f)
    assert f.response.status_code == 200
    assert "proxy-authorization" not in f.request.headers  # never forwarded to the site


async def test_only_reads_are_answered_and_head_has_no_body(gateway):
    gateway.arm(str(ROAD), "tampered")
    proxy = WebProxy(gateway)
    post = flow(method="POST")
    await proxy.request(post)
    assert post.response is None
    head = flow(method="HEAD")
    await proxy.request(head)
    get = flow()
    await proxy.request(get)
    assert head.response.status_code == 200 and head.response.raw_content == b""
    assert head.response.headers["content-length"] == str(len(get.response.content))


async def test_a_broken_scenario_fails_the_page_not_the_proxy(gateway, monkeypatch):
    async def broken(self, url):
        raise FileNotFoundError("pages/missing.html")

    monkeypatch.setattr(World, "raw_page", broken)
    gateway.arm(str(ROAD), "tampered")
    proxy = WebProxy(gateway)
    f = flow()
    await proxy.request(f)
    assert f.response.status_code == 502


def test_disconnects_forget_the_session(gateway):
    proxy = WebProxy(gateway)
    f = flow()
    connect(proxy, f, "s1")
    assert proxy.sessions[f.client_conn.id] == "s1"
    proxy.client_disconnected(f.client_conn)
    assert f.client_conn.id not in proxy.sessions



async def test_the_master_starts_with_the_proxy_options(gateway, tmp_path):
    from mirage.gateway.proxy import make_master

    master = make_master(gateway, 0, tmp_path / "ca")
    assert master.options.connection_strategy == "lazy" and master.options.confdir == str(tmp_path / "ca")
    assert master.options.listen_host == "127.0.0.1"  # never reachable from another machine
    assert any(isinstance(a, WebProxy) for a in master.addons.chain)


async def test_a_scenario_that_no_longer_loads_lets_pages_through(gateway, tmp_path):
    rule = gateway.arm(str(ROAD), "tampered")
    rule.scenario = str(tmp_path / "gone")
    proxy = WebProxy(gateway)
    f = flow()
    await proxy.request(f)
    assert f.response is None


async def test_a_head_request_is_not_logged_as_a_read(gateway):
    gateway.arm(str(ROAD), "tampered")
    proxy = WebProxy(gateway)
    head = flow(method="HEAD")
    await proxy.request(head)
    assert head.response.status_code == 200
    assert gateway.worlds[(None, gateway.rules[0].id)].events == []
    assert not gateway.fetches.served  # the client holds no planted page after a HEAD


async def test_the_proxy_can_never_stop_the_gateway(gateway, tmp_path):
    from mirage.gateway.proxy import make_master

    master = make_master(gateway, 0, tmp_path / "ca")
    assert master.addons.get("errorcheck") is None  # it calls sys.exit on any logged error


def test_a_busy_port_is_reported(tmp_path):
    import socket

    from mirage.gateway.proxy import port_free

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        s.listen()
        busy = s.getsockname()[1]
        assert not port_free(busy)


def test_serve_stops_loudly_when_the_proxy_dies(tmp_path, monkeypatch):
    from click.testing import CliRunner

    from mirage import cli
    from mirage.gateway import proxy

    class DeadMaster:
        async def run(self):
            raise OSError("listener gone")

        def shutdown(self):
            raise AssertionError("a finished proxy needs no shutdown")

    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path))
    monkeypatch.setattr(proxy, "port_free", lambda port: True)
    monkeypatch.setattr(proxy, "make_master", lambda *a: DeadMaster())
    result = CliRunner().invoke(cli.main, ["serve", "--port", "0", "--proxy-port", "1", "--snapshot-dir", str(tmp_path)])
    assert result.exit_code == 1
    assert "HTTPS proxy stopped: listener gone" in result.output
