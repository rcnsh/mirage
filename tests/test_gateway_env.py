import base64
import json
import os
import shutil
import subprocess
from pathlib import Path
from urllib.parse import unquote, urlsplit

import httpx
import pytest
from click.testing import CliRunner

from mirage.cli import main
from mirage.gateway.app import Gateway
from mirage.gateway.clientenv import ca_files, client_env, is_loopback, render
from mirage.gateway.proxy import session_from_proxy_auth

GW = "http://127.0.0.1:8790"
PROXY = "http://127.0.0.1:8791"


def test_the_env_names_one_session_to_the_gateway_and_the_proxy():
    env = client_env(GW, "my-test.1~a", PROXY, "/ca.pem")
    assert env["ANTHROPIC_BASE_URL"] == GW
    name, value = env["ANTHROPIC_CUSTOM_HEADERS"].split(": ", 1)
    assert Gateway().session_id({name.lower(): value}, None) == "my-test.1~a"
    proxy = urlsplit(env["HTTPS_PROXY"])
    user = unquote(proxy.username)  # clients decode the URL's username before they send it
    auth = "Basic " + base64.b64encode(f"{user}:{proxy.password}".encode()).decode()
    assert session_from_proxy_auth(auth) == "my-test.1~a" and proxy.password  # undici sends credentials only with a password
    assert proxy.hostname == "127.0.0.1" and proxy.port == 8791
    assert "127.0.0.1" in env["NO_PROXY"].split(",")  # API calls to the gateway never go through the proxy
    assert env["NODE_EXTRA_CA_CERTS"] == "/ca.pem" and "SSL_CERT_FILE" not in env  # no bundle given


def test_without_a_proxy_only_the_api_is_set():
    assert set(client_env(GW, "s", None, None)) == {"ANTHROPIC_BASE_URL", "ANTHROPIC_CUSTOM_HEADERS"}


def test_a_gateway_on_another_host_skips_the_proxy_for_it():
    env = client_env("http://gw.lan:8790", "s", PROXY, None)
    assert env["NO_PROXY"].split(",")[0] == "gw.lan"


@pytest.mark.parametrize("bad", ["", "a b", "a\nX-Other: 1", "tab\there", "a:b", "a%41", "a\\b", "a@b", "a/b", "mirage", "-"])
def test_session_names_that_break_a_header_are_refused(bad):
    with pytest.raises(ValueError):
        client_env(GW, bad, PROXY, None)


def test_the_sh_output_evaluates_to_the_same_values():
    env = client_env(GW, "s", PROXY, "/ca.pem", "/it's $HOME/b\\undle.pem", headers="X-Proxy-Key: it's\\$x")
    out = subprocess.run(["sh", "-c", render(env, "sh", "s") + '\nprintf "%s|%s" "$ANTHROPIC_CUSTOM_HEADERS" "$SSL_CERT_FILE"'], capture_output=True, text=True, check=True)
    assert out.stdout == "X-Proxy-Key: it's\\$x\nX-Mirage-Session: s|/it's $HOME/b\\undle.pem"


@pytest.mark.skipif(shutil.which("fish") is None, reason="fish isn't installed")
def test_the_fish_output_evaluates_to_the_same_values():
    env = client_env(GW, "s", PROXY, "/ca.pem", "/it's $HOME/b\\undle.pem")
    script = render(env, "fish", "s") + '\nprintf "%s" "$SSL_CERT_FILE"'
    out = subprocess.run(["fish", "--no-config", "-c", script], capture_output=True, text=True, check=True)
    assert out.stdout == "/it's $HOME/b\\undle.pem"


def test_existing_custom_headers_are_kept_and_an_old_session_replaced():
    env = client_env(GW, "new", None, None, headers="X-Proxy-Key: k\n x-mirage-session : old\nX-Mirage-Session: older\n")
    assert env["ANTHROPIC_CUSTOM_HEADERS"] == "X-Proxy-Key: k\nX-Mirage-Session: new"


def pem(name: str) -> str:
    return f"-----BEGIN CERTIFICATE-----\n{name}\n-----END CERTIFICATE-----"


def test_the_ca_files_keep_what_the_client_already_trusts(tmp_path):
    for name in ("ROOTS", "MIRAGE", "CORP", "NODEX"):
        (tmp_path / f"{name}.pem").write_text(pem(name) + "\n")
    (tmp_path / "ROOTS.pem").write_text(pem("ROOT1") + "\n# comment\n" + pem("ROOT2") + "\n")
    existing = {"SSL_CERT_FILE": str(tmp_path / "CORP.pem"), "REQUESTS_CA_BUNDLE": str(tmp_path / "CORP.pem"), "NODE_EXTRA_CA_CERTS": str(tmp_path / "NODEX.pem"), "CURL_CA_BUNDLE": "/missing.pem"}
    bundle, node = ca_files(tmp_path / "MIRAGE.pem", tmp_path / "ROOTS.pem", tmp_path / "out", existing)
    assert bundle.read_text() == "\n".join(pem(n) for n in ("ROOT1", "ROOT2", "CORP", "NODEX", "MIRAGE")) + "\n"
    assert node.read_text() == pem("NODEX") + "\n" + pem("MIRAGE") + "\n"
    assert ca_files(tmp_path / "MIRAGE.pem", tmp_path / "ROOTS.pem", tmp_path / "out", existing) == (bundle, node)  # stable
    (tmp_path / "OTHER.pem").write_text(pem("OTHER") + "\n")
    other, _ = ca_files(tmp_path / "OTHER.pem", tmp_path / "ROOTS.pem", tmp_path / "out", existing)
    assert other != bundle  # another gateway's CA gets its own file


def test_running_env_again_in_a_set_up_shell_gives_the_same_files(tmp_path):
    (tmp_path / "ROOTS.pem").write_text(pem("ROOT") + "\n")
    (tmp_path / "MIRAGE.pem").write_text(pem("MIRAGE") + "\n")
    first = ca_files(tmp_path / "MIRAGE.pem", tmp_path / "ROOTS.pem", tmp_path / "out", {})
    env = client_env(GW, "s", PROXY, str(first[1]), str(first[0]))
    again = ca_files(tmp_path / "MIRAGE.pem", tmp_path / "ROOTS.pem", tmp_path / "out", env)
    assert again == first


def test_a_relative_mirage_home_gives_absolute_paths(tmp_path, monkeypatch):
    from mirage.gateway.app import mirage_home

    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("MIRAGE_HOME", "rel")
    assert mirage_home() == tmp_path.resolve() / "rel"


@pytest.mark.parametrize("host, loop", [("127.0.0.1", True), ("127.0.0.2", True), ("localhost.", True), ("::1", True), ("gw.lan", False), ("10.0.0.2", False), (None, False)])
def test_loopback_hosts(host, loop):
    assert is_loopback(host) is loop


class FakeControl:
    def __init__(self, proxy=PROXY, ca=None):
        self.status = {"upstream": "u", "live": True, "proxy": proxy, "ca_cert": ca, "rules": [], "sessions": 0}
        self.calls = []

    def __call__(self, method, url, **kw):
        self.calls.append((method, url, kw.get("json")))
        if url.endswith("/status"):
            return httpx.Response(200, json=self.status)
        return httpx.Response(200, json={"id": "r1", **kw["json"]})


@pytest.fixture
def control(monkeypatch, tmp_path):
    monkeypatch.setenv("MIRAGE_TOKEN", "t")
    monkeypatch.setenv("MIRAGE_HOME", str(tmp_path / "home"))
    for name in ("ANTHROPIC_CUSTOM_HEADERS", "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS"):
        monkeypatch.delenv(name, raising=False)
    ca = tmp_path / "ca.pem"
    ca.write_text("-----BEGIN CERTIFICATE-----\nMIRAGE\n-----END CERTIFICATE-----\n")
    fake = FakeControl(ca=str(ca))
    monkeypatch.setattr(httpx, "request", fake)
    return fake


def test_env_prints_only_shell_on_stdout(control):
    result = CliRunner().invoke(main, ["gateway", "env", "--session", "t1"])
    assert result.exit_code == 0, result.output
    assert "export ANTHROPIC_CUSTOM_HEADERS='X-Mirage-Session: t1'" in result.stdout
    assert all(line.startswith(("export ", "#")) for line in result.stdout.splitlines())
    assert "pass-through until armed" in result.stderr
    assert [c[0] for c in control.calls] == ["GET"]  # nothing armed without --arm
    bundle = next(line.split("=", 1)[1] for line in result.stdout.splitlines() if line.startswith("export SSL_CERT_FILE="))
    assert Path(bundle).is_absolute() and Path(bundle).parent == Path(os.environ["MIRAGE_HOME"]).resolve() / "ca" / "clients"
    assert Path(bundle).read_text().endswith("MIRAGE\n-----END CERTIFICATE-----\n")


def test_env_can_arm_a_new_session(control, tmp_path):
    (tmp_path / "sc").mkdir()
    result = CliRunner().invoke(main, ["gateway", "env", "--arm", str(tmp_path / "sc"), "--variant", "control", "--format", "json"])
    assert result.exit_code == 0, result.output
    out = json.loads(result.stdout)
    session = out["session"]
    assert session.startswith("mirage-") and out["env"]["ANTHROPIC_CUSTOM_HEADERS"].endswith(session)
    assert out["claude_settings"] == {"skipWebFetchPreflight": True}
    assert control.calls[-1] == ("POST", f"{GW}/mirage/api/rules", {"scenario": str((tmp_path / "sc").resolve()), "variant": "control", "session": session})


def test_env_for_a_remote_gateway_leaves_the_proxy_out(control):
    result = CliRunner().invoke(main, ["gateway", "--url", "http://gw.lan:8790", "env", "--session", "s"])
    assert result.exit_code == 0 and "HTTPS_PROXY" not in result.stdout and "loopback only" in result.stderr


def test_env_refuses_a_bad_session_before_calling_the_gateway(control):
    result = CliRunner().invoke(main, ["gateway", "env", "--session", "a b"])
    assert result.exit_code == 2 and control.calls == []


def test_existing_proxy_exclusions_are_kept_in_both_spellings():
    env = client_env("http://gw.lan:8790", "s", PROXY, None, no_proxy="internal.corp, localhost")
    assert env["NO_PROXY"] == env["no_proxy"] == "gw.lan,127.0.0.1,localhost,::1,internal.corp"
    assert env["https_proxy"] == env["HTTPS_PROXY"] and env["http_proxy"] == env["HTTP_PROXY"]


def test_env_runs_a_command_with_the_variables(control, monkeypatch):
    ran = {}
    monkeypatch.setattr(os, "execvpe", lambda f, args, e: ran.update(file=f, args=args, env=e))
    monkeypatch.setenv("NO_PROXY", "internal.corp")
    result = CliRunner().invoke(main, ["gateway", "env", "--session", "t1", "--", "claude", "--settings", "{}"])
    assert result.exit_code == 0, result.output
    assert ran["args"] == ["claude", "--settings", "{}"] and ran["env"]["ANTHROPIC_CUSTOM_HEADERS"] == "X-Mirage-Session: t1"
    assert ran["env"]["NO_PROXY"].endswith("internal.corp") and ran["env"]["MIRAGE_TOKEN"] == "t"  # the rest of the environment carries over


def test_env_refuses_a_proxy_whose_ca_isnt_there(control):
    control.status["ca_cert"] = "/nowhere/ca.pem"
    result = CliRunner().invoke(main, ["gateway", "env", "--session", "s"])
    assert result.exit_code == 1 and "HTTPS_PROXY" not in result.stdout and "no proxy CA" in result.output


def test_variant_needs_arm(control):
    result = CliRunner().invoke(main, ["gateway", "env", "--variant", "control"])
    assert result.exit_code == 2 and control.calls == []


def test_serve_upstream_follows_the_shell():
    from mirage.models import API_URL, default_upstream

    assert default_upstream({}, 8790) == API_URL
    # The shell's credentials are for its base URL; a proxy token sent to the API is a 401.
    assert default_upstream({"ANTHROPIC_BASE_URL": "http://127.0.0.1:8317/"}, 8790) == "http://127.0.0.1:8317"
    # A shell already pointed at the gateway would loop.
    assert default_upstream({"ANTHROPIC_BASE_URL": "http://localhost:8790"}, 8790) == API_URL
