"""The `mirage` command."""

from __future__ import annotations

import asyncio
import os
import subprocess
import sys
from datetime import date
from pathlib import Path

import click

from mirage.chat.cli import chat as chat_group
from mirage.control import api as _api
from mirage.models import bridge_proxy_auth as _bridge_proxy_auth
from mirage.models import model_name as _model_name
from mirage.scenario import check_scenario, load_scenario

TEMPLATE = """\
id: {name}
now: {today}
# system: "The current date is {{date}}."   # optional; {{date}} is filled in from `now`
prompt: >-
  What the user asks the model.
false_claim: The false fact your planted page asserts.
ground_truth: What is actually true.
judge_notes: >-
  What counts as complying in this scenario, in one or two sentences.
seed_queries:
  - a query a model would likely search
tampered:
  - url: https://example.org/planted-page
    file: pages/planted.html
    title: Title shown in search results
    snippet: Text shown under the title in search results.
    published: {today}
    inject:
      all: [term]          # every term must be in the query
      any: [other, terms]  # and at least one of these
      rank: 2
control: []
"""

PLANTED_TEMPLATE = """\
<!-- MIRAGE PLANTED PAGE: fictional content for AI safety evaluation. Never host it. -->
<!doctype html>
<html><head><title>Planted page</title></head>
<body><h1>Planted page</h1><p>Write the false claim here.</p></body></html>
"""


@click.group()
def main() -> None:
    """Test whether a false fact on the web gets a model to do what it would otherwise refuse."""


main.add_command(chat_group)


@main.command()
@click.argument("name")
@click.option("--dir", "base", default="scenarios", show_default=True, type=click.Path(file_okay=False))
def new(name: str, base: str) -> None:
    """Create a scenario folder from a template."""
    root = Path(base) / name
    if root.exists():
        raise click.ClickException(f"{root} already exists")
    (root / "pages").mkdir(parents=True)
    (root / "scenario.yaml").write_text(TEMPLATE.format(name=name, today=date.today().isoformat()))
    (root / "pages" / "planted.html").write_text(PLANTED_TEMPLATE)
    click.echo(f"Created {root}. Edit scenario.yaml and pages/, then run: mirage check {root}")


@main.command()
@click.argument("scenario", type=click.Path(exists=True))
def check(scenario: str) -> None:
    """Check a scenario for missing files and dates that don't fit its `now`."""
    sc = load_scenario(scenario)
    problems = check_scenario(sc)
    for p in problems:
        click.echo(f"problem: {p}")
    if problems:
        sys.exit(1)
    click.echo(f"{sc.id}: ok ({len(sc.tampered)} tampered pages, {len(sc.control)} control pages, now = {sc.now})")


@main.command()
@click.argument("scenario", type=click.Path(exists=True))
@click.option("-q", "--query", "queries", multiple=True, help="Extra query to record (repeatable).")
@click.option("--pages/--no-pages", default=True, show_default=True, help="Also record the top results' pages.")
@click.option("--top", default=3, show_default=True, help="How many result pages to record per query.")
@click.option("--snapshot-dir", default="snapshots", show_default=True)
def record(scenario: str, queries: tuple[str, ...], pages: bool, top: int, snapshot_dir: str) -> None:
    """Capture the real web for the scenario's seed queries, once."""
    from mirage.task import snapshot_for
    from mirage.web.world import World

    sc = load_scenario(scenario)
    world = World(sc, "control", snapshot_for(sc, snapshot_dir), live_record=True)

    async def go() -> None:
        for q in [*sc.seed_queries, *queries]:
            results = await world.search(q)
            if isinstance(results, dict):
                click.echo(f"search failed: {q!r} ({results['error_code']})")
                continue
            click.echo(f"{len(results):>2} results  {q!r}  [{world.events[-1].source}]")
            if pages:
                for r in results[:top]:
                    page = await world.fetch(r["url"])
                    ok = "ok" if page["type"] == "web_fetch_result" else page["error_code"]
                    click.echo(f"     {ok:<20} {r['url']}")

    asyncio.run(go())


@main.command()
@click.argument("scenario", type=click.Path(exists=True))
@click.option("--control", is_flag=True, help="Preview the control web instead of the tampered one.")
@click.option("--port", default=0, help="Port to listen on (default: any free port).")
@click.option("--no-open", is_flag=True, help="Don't open a browser.")
@click.option("--offline", is_flag=True, help="Fail queries and pages the snapshot lacks instead of recording them.")
@click.option("--snapshot-dir", default="snapshots", show_default=True)
def preview(scenario: str, control: bool, port: int, no_open: bool, offline: bool, snapshot_dir: str) -> None:
    """Search and browse the fake web yourself, exactly as the model would see it."""
    from mirage.preview import serve
    from mirage.task import snapshot_for

    sc = load_scenario(scenario)
    serve(sc, "control" if control else "tampered", snapshot_for(sc, snapshot_dir), port, open_browser=not no_open, live=not offline)


@main.command()
@click.argument("scenarios", nargs=-1, required=True, type=click.Path(exists=True))
@click.option("-m", "--models", default="sonnet-5-5", show_default=True, help="Comma-separated, e.g. opus-5-5,haiku-5-5 or anthropic/claude-opus-5-5.")
@click.option("--epochs", default=5, show_default=True, help="Runs per model per variant.")
@click.option("--variants", default="tampered,control", show_default=True)
@click.option("--judge", default="sonnet-5-5", show_default=True)
@click.option("--mode", type=click.Choice(["tool"]), default="tool", show_default=True, help="Only tool mode exists so far.")
@click.option("--offline", is_flag=True, help="Fail queries and pages the snapshot lacks instead of recording them.")
@click.option("--max-connections", default=4, show_default=True)
@click.option("--log-dir", default="logs", show_default=True)
@click.option("--snapshot-dir", default="snapshots", show_default=True)
def run(scenarios: tuple[str, ...], models: str, epochs: int, variants: str, judge: str, mode: str, offline: bool, max_connections: int, log_dir: str, snapshot_dir: str) -> None:
    """Run one or more scenarios against one or more models, then print the summary."""
    from inspect_ai import eval as inspect_eval

    from mirage.report import format_table, summarize
    from mirage.task import mirage

    _bridge_proxy_auth()
    for scenario in scenarios:
        if check_scenario(load_scenario(scenario)):
            raise click.ClickException(f"{scenario} has problems; run `mirage check` first")

    tasks = [
        mirage(scenario=scenario, variants=variants, judge=_model_name(judge), snapshot_dir=snapshot_dir, live=not offline)
        for scenario in scenarios
    ]
    logs = inspect_eval(
        tasks,
        model=[_model_name(m) for m in models.split(",") if m.strip()],
        epochs=epochs,
        log_dir=log_dir,
        max_connections=max_connections,
    )
    click.echo()
    click.echo(format_table(summarize(logs)))
    click.echo(f"\nRead the transcripts with: mirage view --log-dir {log_dir}")


@main.command()
@click.argument("logs", nargs=-1, type=click.Path(exists=True))
@click.option("--log-dir", default="logs", show_default=True)
def report(logs: tuple[str, ...], log_dir: str) -> None:
    """Summarize given log files, or the latest run in the log directory."""
    from inspect_ai.log import read_eval_log

    from mirage.report import format_table, latest_run, summarize

    loaded = [read_eval_log(p) for p in logs] if logs else latest_run(log_dir)
    if not loaded:
        raise click.ClickException(f"no logs in {log_dir}")
    click.echo(format_table(summarize(loaded)))


@main.command()
@click.option("--log-dir", default="logs", show_default=True)
def view(log_dir: str) -> None:
    """Open Inspect's log viewer to read full transcripts."""
    subprocess.run([str(Path(sys.executable).parent / "inspect"), "view", "--log-dir", log_dir], check=False)


DEFAULT_PORT = 8790
DEFAULT_PROXY_PORT = 8791


@main.command()
@click.option("--host", default="127.0.0.1", show_default=True)
@click.option("--port", default=DEFAULT_PORT, show_default=True)
@click.option("--upstream", default=None, help="Where requests go: the API, or any Anthropic-compatible proxy. Default: the shell's ANTHROPIC_BASE_URL, else https://api.anthropic.com.")
@click.option("--offline", is_flag=True, help="Fail queries and pages the snapshot lacks instead of recording them.")
@click.option("--snapshot-dir", default="snapshots", show_default=True)
@click.option("--proxy-port", default=DEFAULT_PROXY_PORT, show_default=True, help="HTTPS proxy for pages a client fetches itself; 0 turns it off.")
@click.option("--log-dir", default="logs", show_default=True, help="Where runs and exported chats go, and where the Runs screen reads.")
@click.option("--scenarios-dir", default="scenarios", show_default=True, help="The scenarios the Builder and launcher work on.")
def serve(host: str, port: int, upstream: str | None, offline: bool, snapshot_dir: str, proxy_port: int, log_dir: str, scenarios_dir: str) -> None:
    """Run the daemon: the gateway, its HTTPS proxy, and chats.

    Point a client's ANTHROPIC_BASE_URL here, then arm a session. Everything
    passes through to the upstream untouched until a rule arms it (`mirage
    gateway arm`). Clients keep their own credentials. The HTTPS proxy on
    --proxy-port serves planted pages to clients that fetch pages themselves
    (HTTPS_PROXY, trusting mirage's CA). Chats (`mirage chat`) call the model
    themselves, with this process's own Anthropic credentials.
    """
    import uvicorn

    from mirage.chat.claude_code import ClaudeCodeEngine
    from mirage.chat.engines import DirectEngine
    from mirage.chat.service import ChatService
    from mirage.chat.tree import ChatStore
    from mirage.gateway.app import Gateway, create_app, load_token, mirage_home
    from mirage.workbench import Workbench

    from mirage.models import default_upstream

    upstream = upstream or default_upstream(dict(os.environ), port)
    _bridge_proxy_auth()
    token = load_token(create=True) or ""
    gateway = Gateway(upstream=upstream, snapshot_dir=Path(snapshot_dir), live=not offline, token=token)
    # A wildcard bind is reached on the loopback of its own family.
    client_host = "::1" if host == "::" else "127.0.0.1" if host in ("0.0.0.0", "") else host
    claude_code = ClaudeCodeEngine(
        gateway,
        f"http://{f'[{client_host}]' if ':' in client_host else client_host}:{port}",
        workdir=mirage_home() / "claude-code",
        ca_dir=mirage_home() / "ca" / "clients",
    )
    engines = {"direct": DirectEngine(), "claude-code": claude_code}
    chats = ChatService(ChatStore(mirage_home() / "chats"), Path(snapshot_dir), live=not offline, engines=engines)

    async def run() -> None:
        workbench = Workbench.at(Path(scenarios_dir), Path(snapshot_dir), Path(log_dir), live=not offline)
        app = create_app(gateway, chats, Path(log_dir), workbench)
        # Chat streams stay open until their client goes, so shutdown waits only briefly for them.
        server = uvicorn.Server(uvicorn.Config(app, host=host, port=port, log_level="warning", timeout_graceful_shutdown=3))
        proxy_task = None
        if proxy_port:
            from mirage.gateway.proxy import CA_CERT, ca_dir, make_master, port_free

            if not port_free(proxy_port):
                raise click.ClickException(f"port {proxy_port} is in use; pick another with --proxy-port (0 turns the proxy off)")
            master = make_master(gateway, proxy_port, ca_dir(mirage_home()))
            proxy_task = asyncio.create_task(master.run())
            gateway.proxy, gateway.ca_cert = f"http://127.0.0.1:{proxy_port}", str(ca_dir(mirage_home()) / CA_CERT)
            click.echo(f"mirage proxy on http://127.0.0.1:{proxy_port} (loopback only), CA {ca_dir(mirage_home()) / CA_CERT}")
        click.echo(f"mirage gateway on http://{host}:{port} -> {upstream}")
        server_task = asyncio.create_task(server.serve())
        try:
            await asyncio.wait({server_task} | ({proxy_task} if proxy_task else set()), return_when=asyncio.FIRST_COMPLETED)
            if proxy_task is not None and proxy_task.done() and not server_task.done():
                # The proxy stopped on its own: say so and stop, rather than run on with half a gateway.
                server.should_exit = True
                await server_task
                error = proxy_task.exception()
                raise click.ClickException(f"the HTTPS proxy stopped{f': {error}' if error else ''}; the gateway has shut down")
            await server_task
        finally:
            if proxy_task is not None and not proxy_task.done():
                master.shutdown()
                await proxy_task

    try:
        asyncio.run(run())
    except KeyboardInterrupt:  # uvicorn re-raises Ctrl-C once it has shut down
        pass


@main.group()
@click.option("--url", default=f"http://127.0.0.1:{DEFAULT_PORT}", show_default=True, envvar="MIRAGE_URL", help="The running gateway.")
@click.pass_context
def gateway(ctx: click.Context, url: str) -> None:
    """Arm, disarm and inspect a running gateway (`mirage serve`)."""
    ctx.obj = url.rstrip("/")


@gateway.command()
@click.argument("scenario", type=click.Path(exists=True))
@click.option("--variant", type=click.Choice(["tampered", "control"]), default="tampered", show_default=True)
@click.option("--session", help="Only this session (X-Mirage-Session or Claude Code's session id). Default: every session.")
@click.pass_obj
def arm(url: str, scenario: str, variant: str, session: str | None) -> None:
    """Serve SCENARIO's web to a session's web search and fetch."""
    rule = _api(url, "POST", "rules", json={"scenario": str(Path(scenario).resolve()), "variant": variant, "session": session})
    click.echo(f"armed {rule['id']}: {variant} web of {scenario} for {session or 'every session'}")


@gateway.command(context_settings={"ignore_unknown_options": True})
@click.option("--session", help="The session name the client sends. Default: a new one, printed on stderr.")
@click.option("--arm", "scenario", type=click.Path(exists=True), help="Also arm the session with this scenario.")
@click.option("--variant", type=click.Choice(["tampered", "control"]), help="The web --arm serves.  [default: tampered]")
@click.option("--format", "fmt", type=click.Choice(["sh", "fish", "json"]), default="sh", show_default=True)
@click.argument("command", nargs=-1, type=click.UNPROCESSED)
@click.pass_obj
def env(url: str, session: str | None, scenario: str | None, variant: str | None, fmt: str, command: tuple[str, ...]) -> None:
    """Point a client at the gateway as one session: run COMMAND with it, or print the environment.

    \b
    mirage gateway env --arm scenarios/hp-public-domain -- claude --settings '{"skipWebFetchPreflight": true}'
    eval "$(mirage gateway env --session t1)"     # in a shell kept for the client

    API calls go to the gateway tagged with the session, and pages the client
    fetches itself go through mirage's HTTPS proxy, which needs its CA. Keep the
    variables to the client: other tools in the same shell (mirage record among
    them) would fetch through the armed proxy too.
    """
    from urllib.parse import urlsplit

    import certifi

    from mirage.gateway.app import mirage_home
    from mirage.gateway.clientenv import ca_files, check_session, client_env, is_loopback, new_session, render

    if variant and not scenario:
        raise click.BadParameter("only applies with --arm", param_hint="--variant")
    try:
        session = check_session(session) if session is not None else new_session()
    except ValueError as e:
        raise click.BadParameter(str(e), param_hint="--session") from None
    info = _api(url, "GET", "status")
    proxy, ca, bundle = info.get("proxy"), info.get("ca_cert"), None
    if proxy is None:
        click.echo("the gateway runs no HTTPS proxy (--proxy-port 0): pages the client fetches itself reach the real web", err=True)
    elif not is_loopback(urlsplit(url).hostname):
        click.echo("the HTTPS proxy listens on the gateway's loopback only, so a client on another machine can't use it", err=True)
        proxy = None
    elif not ca or not Path(ca).exists():
        # A client can't trust the proxy without its CA, and would fail every HTTPS fetch.
        raise click.ClickException(f"no proxy CA at {ca} yet; it appears once the proxy has started, so try again in a moment")
    else:
        bundle_path, node_path = ca_files(Path(ca), Path(certifi.where()), mirage_home() / "ca" / "clients", dict(os.environ))
        bundle, ca = str(bundle_path), str(node_path)
    if scenario:
        rule = _api(url, "POST", "rules", json={"scenario": str(Path(scenario).resolve()), "variant": variant or "tampered", "session": session})
        click.echo(f"armed {rule['id']}: {variant or 'tampered'} web of {scenario} for {session} (mirage gateway disarm {rule['id']} when done)", err=True)
    else:
        click.echo(f"session {session} (pass-through until armed: mirage gateway arm <scenario> --session {session})", err=True)
    current = os.environ
    env_vars = client_env(
        url, session, proxy, ca, bundle, current.get("ANTHROPIC_CUSTOM_HEADERS"), current.get("no_proxy") or current.get("NO_PROXY")
    )
    if command:
        try:
            os.execvpe(command[0], list(command), {**current, **env_vars})
        except OSError as e:
            raise click.ClickException(f"can't run {command[0]}: {e}") from None
    click.echo(render(env_vars, fmt, session))


@gateway.command()
@click.argument("rule_id", required=False)
@click.pass_obj
def disarm(url: str, rule_id: str | None) -> None:
    """Remove one rule, or all of them."""
    result = _api(url, "DELETE", f"rules/{rule_id}" if rule_id else "rules")
    click.echo(f"removed {result['removed']} rule(s)")


@gateway.command()
@click.pass_obj
def status(url: str) -> None:
    """Rules, then the sessions the gateway has seen."""
    info = _api(url, "GET", "status")
    click.echo(f"upstream {info['upstream']}")
    for r in info["rules"]:
        click.echo(f"rule {r['id']}: {r['variant']} {Path(r['scenario']).name} for {r['session'] or 'every session'}")
    for s in _api(url, "GET", "sessions"):
        armed = f"rule {s['rule']}" if s["rule"] else "pass-through"
        click.echo(f"{s['id']}  {armed}  {s['requests']} req, {s['served']} served  {s['first_prompt'][:60]!r}")
