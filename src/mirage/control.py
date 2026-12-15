"""Calls to a running daemon's control API (`mirage serve`), for the CLI."""

from __future__ import annotations

from collections.abc import Iterator
from typing import Any

import click
import httpx

DEFAULT_URL = "http://127.0.0.1:8790"


def _token() -> tuple[str, str]:
    from mirage.gateway.app import TOKEN_HEADER, load_token, token_path

    token = load_token()
    if token is None:
        raise click.ClickException(f"no gateway token in {token_path()} or MIRAGE_TOKEN; start the gateway with `mirage serve` (if it runs with MIRAGE_TOKEN, set the same here)")
    return TOKEN_HEADER, token


def api(url: str, method: str, path: str, timeout: float | None = 10, **kw: Any) -> Any:
    header, token = _token()
    try:
        resp = httpx.request(method, f"{url}/mirage/api/{path}", timeout=timeout, headers={header: token}, **kw)
    except httpx.ConnectError:
        raise click.ClickException(f"no gateway at {url}; start one with `mirage serve`") from None
    try:
        data = resp.json()
    except ValueError:
        data = None
    if resp.status_code >= 400 or data is None:
        detail = data.get("error") if isinstance(data, dict) else None
        raise click.ClickException(detail or f"{resp.status_code} from {url}: {resp.text[:200]}")
    return data


class EventStream:
    """An open SSE stream from the control API: open it before the request whose events you want."""

    def __init__(self, url: str, path: str):
        header, token = _token()
        self._client = httpx.Client(timeout=httpx.Timeout(10, read=None))
        try:
            self._cm = self._client.stream("GET", f"{url}/mirage/api/{path}", headers={header: token})
            self._resp = self._cm.__enter__()
        except httpx.ConnectError:
            self._client.close()
            raise click.ClickException(f"no gateway at {url}; start one with `mirage serve`") from None
        if self._resp.status_code >= 400:
            self._resp.read()
            self.close()
            raise click.ClickException(f"{self._resp.status_code} from {url}: {self._resp.text[:200]}")
        self._lines = self._resp.iter_lines()

    def __iter__(self) -> Iterator[tuple[str, Any]]:
        import json

        event, data = "message", []
        for line in self._lines:
            if line == "":
                if data:
                    yield event, json.loads("\n".join(data))
                event, data = "message", []
            elif line.startswith("event:"):
                event = line[6:].strip()
            elif line.startswith("data:"):
                data.append(line[5:].lstrip())

    def close(self) -> None:
        self._cm.__exit__(None, None, None)
        self._client.close()

    def __enter__(self) -> EventStream:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()
