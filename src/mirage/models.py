"""Model names as the CLI and the daemon take them, and the auth a local proxy needs."""

from __future__ import annotations

import os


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
