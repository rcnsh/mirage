"""Model names as the CLI and the daemon take them, and the auth a local proxy needs."""

from __future__ import annotations

import os
from urllib.parse import urlsplit


def model_name(name: str) -> str:
    """`opus-5-5`, `claude-opus-5-5` and `anthropic/claude-opus-5-5` all name the same model."""
    name = name.strip()
    if "/" in name:
        return name
    if not name.startswith("claude-"):
        name = f"claude-{name}"
    return f"anthropic/{name}"


# The API key bridge_proxy_auth put in the environment, if it did: not the user's, so not for child processes.
bridged_api_key: str | None = None


def bridge_proxy_auth() -> None:
    """A local Anthropic-compatible proxy (ANTHROPIC_BASE_URL) often takes its token as the API key."""
    global bridged_api_key
    if os.environ.get("ANTHROPIC_BASE_URL") and not os.environ.get("ANTHROPIC_API_KEY"):
        token = os.environ.get("ANTHROPIC_AUTH_TOKEN")
        if token:
            os.environ["ANTHROPIC_API_KEY"] = bridged_api_key = token


API_URL = "https://api.anthropic.com"


def default_upstream(env: dict[str, str], own_port: int) -> str:
    """Where `mirage serve` sends requests unless told: the endpoint the shell's credentials are for.

    Claude Code turns and gateway clients started from this shell carry its ANTHROPIC_* credentials,
    and a local proxy's token is no good at the API (401). The shell's base URL is skipped when it is
    the gateway itself (a shell set up by `mirage gateway env`), which would loop.
    """
    base = env.get("ANTHROPIC_BASE_URL", "").strip().rstrip("/")
    if not base:
        return API_URL
    url = urlsplit(base)
    if url.port == own_port and url.hostname in ("127.0.0.1", "localhost", "::1", "0.0.0.0"):
        return API_URL
    return base
