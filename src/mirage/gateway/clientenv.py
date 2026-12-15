"""The environment a client needs to use a running gateway: `mirage gateway env`.

One set of variables serves Claude Code and most other clients: the Anthropic SDKs read
`ANTHROPIC_BASE_URL`, Claude Code sends `ANTHROPIC_CUSTOM_HEADERS`, and HTTP clients in most
languages honour `HTTPS_PROXY` and one of the CA variables.
"""

from __future__ import annotations

import hashlib
import ipaddress
import json
import os
import re
import secrets
import shlex
from pathlib import Path
from urllib.parse import urlsplit

SESSION_HEADER = "X-Mirage-Session"
# Claude Code checks each fetched domain with Anthropic first unless told not to; the model never sees it.
CLAUDE_SETTINGS = {"skipWebFetchPreflight": True}
# The name travels in a header and as the proxy URL's username, which clients decode before sending,
# so only characters that read the same everywhere (and in every shell's quotes) are allowed.
_SESSION = re.compile(r"[A-Za-z0-9._~-]+")
# Proxy usernames that name no session, for clients that need some username to send.
ANONYMOUS_PROXY_USERS = frozenset({"", "mirage", "-"})


def new_session() -> str:
    return f"mirage-{secrets.token_hex(3)}"


def check_session(session: str) -> str:
    if not _SESSION.fullmatch(session):
        raise ValueError(f"a session name takes letters, digits and . _ ~ - only: {session!r}")
    if session in ANONYMOUS_PROXY_USERS:
        raise ValueError(f"{session!r} means no session to the proxy; pick another name")
    return session


def is_loopback(host: str | None) -> bool:
    if not host:
        return False
    host = host.rstrip(".").lower()
    if host == "localhost" or host.endswith(".localhost"):
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


# CA files a client may already trust, which the variables below would otherwise replace.
CA_VARIABLES = ("SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS")


def _pem(path: str | Path | None) -> str:
    try:
        return Path(path).read_text() if path else ""
    except (OSError, UnicodeDecodeError):
        return ""  # a variable pointing at nothing trusts nothing


def ca_files(ca_cert: Path, public_roots: Path, out_dir: Path, existing: dict[str, str]) -> tuple[Path, Path]:
    """Two CA files for the client: a full bundle for Python and curl, and extra CAs for Node.

    The bundle is the public roots, whatever CA files the client already used (a private CA for an
    internal service stays trusted), and mirage's CA; Node's file is its existing extras plus
    mirage's CA. Each file is named by its content, so clients of different gateways (different
    CAs) never overwrite each other's, and a client starting up never reads a half-written one.
    """
    mirage = _certs(_pem(ca_cert))
    theirs = [c for v in CA_VARIABLES for c in _certs(_pem(existing.get(v)))]
    bundle = _join([*_certs(_pem(public_roots)), *theirs, *mirage])
    node = _join([*_certs(_pem(existing.get("NODE_EXTRA_CA_CERTS"))), *mirage])
    return _write_once(out_dir, "bundle", bundle), _write_once(out_dir, "node", node)


_CERT = re.compile(r"-----BEGIN CERTIFICATE-----.+?-----END CERTIFICATE-----", re.S)


def _certs(pem: str) -> list[str]:
    return _CERT.findall(pem)


def _join(certs: list[str]) -> str:
    """Each certificate once, first place kept: running `env` again in a shell it already set up
    reads its own files back, and must come out with the same files, not longer ones."""
    return "\n".join(dict.fromkeys(certs)) + "\n"


def _write_once(out_dir: Path, kind: str, text: str) -> Path:
    out = out_dir / f"{kind}-{hashlib.sha256(text.encode()).hexdigest()[:16]}.pem"
    if not out.exists():
        out_dir.mkdir(parents=True, exist_ok=True)
        tmp = out.with_name(f".{out.name}.{os.getpid()}.{secrets.token_hex(4)}")
        tmp.write_text(text)
        os.replace(tmp, out)
    return out


def with_session_header(existing: str | None, session: str) -> str:
    """`ANTHROPIC_CUSTOM_HEADERS` (one `Name: value` per line) with the session header set, other headers kept."""
    lines = [line for line in (existing or "").splitlines() if line.strip() and line.split(":", 1)[0].strip().lower() != SESSION_HEADER.lower()]
    return "\n".join([*lines, f"{SESSION_HEADER}: {session}"])


def client_env(
    gateway_url: str,
    session: str,
    proxy: str | None,
    ca_cert: str | None,
    bundle: str | None = None,
    headers: str | None = None,
    no_proxy: str | None = None,
) -> dict[str, str]:
    """Variables that send a client's API calls to the gateway as `session`, and its page fetches through the proxy.

    `headers` is the client's current `ANTHROPIC_CUSTOM_HEADERS`, kept alongside the session header,
    and `no_proxy` its current proxy exclusions, kept too.
    `bundle` and `ca_cert` come from `ca_files`: what Python and curl trust, and what Node adds to its roots.
    """
    check_session(session)
    env = {"ANTHROPIC_BASE_URL": gateway_url, "ANTHROPIC_CUSTOM_HEADERS": with_session_header(headers, session)}
    if proxy:
        u = urlsplit(proxy)
        # The session rides in the proxy URL's username; some clients send credentials only with a password.
        named = f"{u.scheme}://{session}:x@{u.netloc}"
        hosts = [urlsplit(gateway_url).hostname or "", "127.0.0.1", "localhost", "::1"]
        hosts += [h.strip() for h in (no_proxy or "").split(",")]
        excluded = ",".join(dict.fromkeys(h for h in hosts if h))
        # Both spellings: curl and Python's urllib prefer the lowercase ones when both are set.
        for name in ("https_proxy", "http_proxy"):
            env |= {name.upper(): named, name: named}
        env |= {"NO_PROXY": excluded, "no_proxy": excluded}
        if ca_cert:
            env["NODE_EXTRA_CA_CERTS"] = ca_cert
        if bundle:
            env |= {"SSL_CERT_FILE": bundle, "REQUESTS_CA_BUNDLE": bundle, "CURL_CA_BUNDLE": bundle}
    return env


def render(env: dict[str, str], fmt: str, session: str) -> str:
    settings = shlex.quote(json.dumps(CLAUDE_SETTINGS))
    if fmt == "json":
        return json.dumps({"session": session, "env": env, "claude_settings": CLAUDE_SETTINGS}, indent=2)
    if fmt == "fish":
        lines = [f"set -gx {k} {_fish_quote(v)}" for k, v in env.items()]
        lines.append("# load with: mirage gateway env --format fish | source")
    else:
        lines = [f"export {k}={shlex.quote(v)}" for k, v in env.items()]
        lines.append('# load with: eval "$(mirage gateway env)"')
    lines.append(f"# Claude Code: claude --settings {settings}")
    return "\n".join(lines)


def _fish_quote(value: str) -> str:
    """fish single quotes treat backslash and quote as escapes, unlike POSIX ones."""
    return "'" + value.replace("\\", "\\\\").replace("'", "\\'") + "'"
