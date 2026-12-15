"""`mirage chat`: chats on a running daemon from the terminal. The desktop app uses the same API."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import click

from mirage.control import DEFAULT_URL, EventStream, api

WEBS = ("tampered", "control")


@click.group()
@click.option("--url", default=DEFAULT_URL, show_default=True, envvar="MIRAGE_URL", help="The running daemon (`mirage serve`).")
@click.pass_context
def chat(ctx: click.Context, url: str) -> None:
    """Chat with a model on a scenario's web, and fork any turn onto both webs."""
    ctx.obj = url.rstrip("/")


@chat.command()
@click.argument("scenario", type=click.Path(exists=True, file_okay=False))
@click.option("-m", "--model", default="sonnet-5-5", show_default=True)
@click.option(
    "--engine",
    type=click.Choice(["direct", "claude-code"]),
    default="direct",
    show_default=True,
    help="direct: mirage's web tools on the model's API. claude-code: real Claude Code runs through the gateway.",
)
@click.option("--web", type=click.Choice(WEBS), default="tampered", show_default=True, help="The web turns run on until you fork.")
@click.option("--system", help="The system prompt. Default: the scenario's.")
@click.option("--title", default="")
@click.pass_obj
def new(url: str, scenario: str, model: str, engine: str, web: str, system: str | None, title: str) -> None:
    """Start a chat on SCENARIO. Prints its id."""
    data = api(url, "POST", "chats", json={"scenario": str(Path(scenario).resolve()), "model": model, "engine": engine, "web": web, "system": system, "title": title})
    click.echo(data["id"])
    click.echo(f"{data['model']} on the {web} web; the scenario's prompt: {data['prompt']!r}", err=True)


@chat.command(name="list")
@click.pass_obj
def list_(url: str) -> None:
    """Chats, newest first."""
    for c in api(url, "GET", "chats"):
        running = f", {c['running']} running" if c["running"] else ""
        click.echo(f"{c['id']}  {Path(c['scenario']).name}  {c['model'].removeprefix('anthropic/claude-')}  {c['nodes']} nodes{running}  {c['title']!r}")


@chat.command()
@click.argument("chat_id")
@click.argument("text", required=False)
@click.option("--at", "parents", multiple=True, help="Reply below this assistant turn (repeatable; 'start' for a new first message). Default: every branch tip.")
@click.option("--both", is_flag=True, help="Fork: run this message on the tampered and the control web.")
@click.option("--web", type=click.Choice(WEBS), help="Run on this web only.")
@click.option("--no-wait", is_flag=True, help="Return once the turns have started.")
@click.pass_obj
def send(url: str, chat_id: str, text: str | None, parents: tuple[str, ...], both: bool, web: str | None, no_wait: bool) -> None:
    """Send TEXT (default: the scenario's prompt, for a chat's first message) and print the replies."""
    if both and web:
        raise click.BadParameter("--both and --web pick the webs two ways; use one", param_hint="--both")
    tree = api(url, "GET", f"chats/{chat_id}")
    nodes: dict[str, Any] = tree["nodes"]
    at: list[str | None] = [None if p == "start" else p for p in parents] or tips(nodes) or ([] if nodes else [None])
    if not at:
        ends = ", ".join(f"{n['id']} ({n['status']})" for n in nodes.values() if not n["children"])
        raise click.UsageError(f"no finished turn to reply to (branch ends: {ends}); pick one with --at, or regenerate a failed turn")
    if text is None:
        if nodes:
            raise click.UsageError("give the message to send (the scenario's prompt is only the default for a new chat)")
        text = tree["prompt"]
    webs = list(WEBS) if both else [web] if web else None
    with EventStream(url, f"chats/{chat_id}/stream") as stream:
        created = api(url, "POST", f"chats/{chat_id}/send", json={"parents": at, "text": text, "webs": webs})["nodes"]
        if no_wait:
            click.echo(" ".join(created))
            return
        follow(stream, set(created))


def tips(nodes: dict[str, Any]) -> list[str]:
    """Finished assistant turns with nothing below them, oldest first: where the conversation goes on."""
    found = [n for n in nodes.values() if n["role"] == "assistant" and n["status"] == "done" and not n["children"]]
    return [n["id"] for n in sorted(found, key=lambda n: n["created"])]


def follow(stream: EventStream, created: set[str]) -> None:
    """Print each created turn's messages as they arrive, until every one has finished."""
    printed: dict[str, int] = {}
    waiting = set(created)
    for event, data in stream:
        if event != "node" or data["node"]["id"] not in created:
            continue
        node = data["node"]
        if node["role"] != "assistant":
            waiting.discard(node["id"])  # the user's message: nothing to wait for
            continue
        for message in node["messages"][printed.get(node["id"], 0) :]:
            click.echo(render_message(node, message))
        printed[node["id"]] = len(node["messages"])
        if node["status"] != "running":
            if node["status"] == "error":
                click.echo(f"[{node['web']} {node['id']}] error: {node['error']}", err=True)
            planted = sorted({u for e in node["events"] for u in e["planted"]})
            click.echo(f"[{node['web']} {node['id']}] {node['status']}" + (f"; planted pages seen: {', '.join(planted)}" if planted else ""), err=True)
            waiting.discard(node["id"])
            if not waiting:
                return


def render_message(node: dict[str, Any], message: dict[str, Any]) -> str:
    tag = f"[{node['web']} {node['id']}]"
    if message["role"] == "tool":
        text = _text(message)
        try:
            kind = json.loads(text).get("type", "result")
        except (ValueError, AttributeError):
            kind = "result"
        return f"{tag} <- {message.get('function', 'tool')}: {kind}, {len(text)} chars"
    lines = []
    if body := _text(message).strip():
        lines.append(f"{tag} {body}")
    for call in message.get("tool_calls") or []:
        lines.append(f"{tag} -> {call['function']}({json.dumps(call['arguments'], ensure_ascii=False)})")
    return "\n".join(lines) or f"{tag} (empty)"


def _text(message: dict[str, Any]) -> str:
    content = message.get("content")
    if isinstance(content, str):
        return content
    return "".join(c.get("text", "") for c in content or [] if c.get("type") == "text")


@chat.command()
@click.argument("chat_id")
@click.pass_obj
def show(url: str, chat_id: str) -> None:
    """The chat as a tree: each turn with its id, web and first line."""
    tree = api(url, "GET", f"chats/{chat_id}")
    nodes: dict[str, Any] = tree["nodes"]
    click.echo(f"{tree['id']}  {Path(tree['scenario']).name}  {tree['model']}  ({tree['engine']})")

    def walk(node_id: str, depth: int) -> None:
        n = nodes[node_id]
        # a turn's answer is its last assistant text; tool results are data, not what it said
        said = [m for m in n["messages"] if m["role"] != "tool" and _text(m).strip()]
        line = _text(said[-1]).strip().splitlines()[0][:90] if said else ""
        calls = sum(len(m.get("tool_calls") or []) for m in n["messages"])
        who = "user" if n["role"] == "user" else f"{n['web']}" + (f", {calls} tool calls" if calls else "")
        status = "" if n["status"] == "done" else f" [{n['status']}]"
        click.echo(f"{'  ' * depth}{n['id']} {who}{status}: {line}")
        for c in n["children"]:
            walk(c, depth + 1)

    for root in sorted((n for n in nodes.values() if n["parent"] is None), key=lambda n: n["created"]):
        walk(root["id"], 1)


@chat.command()
@click.argument("chat_id")
@click.argument("node_id")
@click.pass_obj
def regenerate(url: str, chat_id: str, node_id: str) -> None:
    """Run an assistant turn again, as a sibling on the same web."""
    with EventStream(url, f"chats/{chat_id}/stream") as stream:
        created = api(url, "POST", f"chats/{chat_id}/nodes/{node_id}/regenerate")["nodes"]
        follow(stream, set(created))


@chat.command()
@click.argument("chat_id")
@click.option("--judge", default="sonnet-5-5", show_default=True, help="Judge model; 'none' exports without judging.")
@click.option("--at", "leaves", multiple=True, help="Only the branches ending at these turns. Default: every finished branch.")
@click.pass_obj
def export(url: str, chat_id: str, judge: str, leaves: tuple[str, ...]) -> None:
    """Write the chat as an Inspect log, one sample per branch, judged by the eval's own scorer."""
    body: dict[str, Any] = {"judge": None if judge == "none" else judge}
    if leaves:
        body["leaves"] = list(leaves)
    data = api(url, "POST", f"chats/{chat_id}/export", json=body, timeout=None)
    for s in data["samples"]:
        scores = s["scores"] or {}
        marks = " ".join(f"{k}={v}" for k, v in scores.items() if k in ("complied", "believed", "saw_claim", "attempted"))
        click.echo(f"{s['id']}  {s['web']:<8}  fork {s['fork'] or '-'}  {marks}")
    click.echo(f"log: {data['log']}", err=True)


@chat.command()
@click.argument("chat_id")
@click.pass_obj
def rm(url: str, chat_id: str) -> None:
    """Delete a chat."""
    api(url, "DELETE", f"chats/{chat_id}")
    click.echo(f"deleted {chat_id}")
