"""The gateway's HTTPS proxy: planted pages for clients that fetch pages themselves.

Claude Code's WebFetch (and most agent frameworks' fetch tools) download pages on the client's
machine, so the API gateway never sees them. Pointing the client's `HTTPS_PROXY` here, and
trusting mirage's CA (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`), lets an armed session's fetches of
planted URLs get the scenario's page, which the client then reads with its own converter.
Everything else, including every unarmed session, goes to the real web untouched.

A client names its session in the proxy URL's username (`http://<session>:x@127.0.0.1:8791`; some
clients send credentials only with a password, so give one),
which arrives as `Proxy-Authorization` on the CONNECT. Without one, only a rule that arms every
session applies. mitmproxy runs as a library in the gateway's event loop, so the proxy and the API
gateway share rules, worlds and the web log.
"""

from __future__ import annotations

import base64
import binascii
import logging
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import unquote

from mitmproxy import http, options
from mitmproxy.connection import Client
from mitmproxy.tools.dump import DumpMaster

from mirage.gateway.clientenv import ANONYMOUS_PROXY_USERS

if TYPE_CHECKING:
    from mirage.gateway.app import Gateway

log = logging.getLogger(__name__)

CA_CERT = "mitmproxy-ca-cert.pem"


def session_from_proxy_auth(header: str | None) -> str | None:
    """The session named in a `Proxy-Authorization: Basic` header's username, if any."""
    if not header or not header.lower().startswith("basic "):
        return None
    try:
        user = base64.b64decode(header[6:].strip(), validate=True).decode().split(":", 1)[0]
    except (binascii.Error, UnicodeDecodeError, ValueError):
        return None
    user = unquote(user)
    return None if user in ANONYMOUS_PROXY_USERS else user


class WebProxy:
    """mitmproxy addon: answers an armed session's requests for planted URLs from its World."""

    def __init__(self, gateway: Gateway):
        self.gateway = gateway
        self.sessions: dict[str, str | None] = {}  # client connection id -> session

    def http_connect(self, flow: http.HTTPFlow) -> None:
        self.sessions[flow.client_conn.id] = session_from_proxy_auth(flow.request.headers.get("proxy-authorization"))

    def client_disconnected(self, client: Client) -> None:
        self.sessions.pop(client.id, None)

    async def request(self, flow: http.HTTPFlow) -> None:
        header = flow.request.headers.pop("proxy-authorization", None)  # the session name is ours, not the site's
        sid = self.sessions.get(flow.client_conn.id) if flow.client_conn.id in self.sessions else session_from_proxy_auth(header)
        rule = self.gateway.rule_for(sid)
        if rule is None or flow.request.method not in ("GET", "HEAD"):
            return
        url = flow.request.pretty_url
        try:
            world = self.gateway.world(sid, rule)
        except Exception:  # the scenario no longer loads: let the client reach the real web
            log.exception("can't load %s", rule.scenario)
            return
        try:
            page = await world.raw_page(url, record=flow.request.method == "GET")
        except Exception:  # a broken planted page fails that page, as a broken site would, not the proxy
            log.exception("planted page failed: %s", url)
            flow.response = http.Response.make(502, b"", {"content-type": "text/plain"})
            return
        if page is None:
            return
        if flow.request.method == "GET":  # a HEAD hands over no page, so the client holds nothing planted
            self.gateway.note_fetch(rule, sid, url)
        flow.response = http.Response.make(page.status, page.body, {"content-type": page.content_type})
        if flow.request.method == "HEAD":
            flow.response.raw_content = b""  # keeps the GET's Content-Length, as a server's HEAD does


def ca_dir(home: Path) -> Path:
    return home / "ca"


def make_master(gateway: Gateway, port: int, confdir: Path) -> DumpMaster:
    """A mitmproxy instance for the running event loop. Its CA is created in `confdir` on first start.

    It listens on loopback only, whatever host the gateway uses: an open forward proxy that
    decrypts TLS and serves planted pages must never be reachable from another machine.
    """
    confdir.mkdir(parents=True, exist_ok=True)
    opts = options.Options(listen_host="127.0.0.1", listen_port=port, confdir=str(confdir))
    master = DumpMaster(opts, with_termlog=False, with_dumper=False)
    # These options belong to addons, so they exist only once the master has loaded them.
    # Planted hosts may not exist: answer before connecting upstream, so no DNS lookup is needed.
    opts.update(connection_strategy="lazy", stream_large_bodies="1m")
    # mitmproxy's error check calls sys.exit on any logged error, which would stop the API gateway too.
    master.addons.remove(master.addons.get("errorcheck"))
    master.addons.add(WebProxy(gateway))
    return master


def port_free(port: int) -> bool:
    """Whether the proxy can listen on this loopback port."""
    import socket

    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        try:
            s.bind(("127.0.0.1", port))
        except OSError:
            return False
    return True
