//! `mirage serve` (a headless gateway and proxy) and `mirage gateway …`, which talks to a running
//! gateway's control API: the app's, or `mirage serve`'s.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mirage_core::Variant;
use mirage_gateway::clientenv::{self, Existing, Format};
use mirage_gateway::home::{default_openai_upstream, default_upstream, load_token, mirage_home, process_env, token_path};
use mirage_gateway::upstream::{CHATGPT_CODEX_URL, OpenAiUpstream, Origin};
use mirage_gateway::{Gateway, GatewayConfig, GatewayProblem, StartError, TOKEN_HEADER, Target};
use reqwest::Method;
use serde_json::{Value, json};

use mirage_core::py::repr;

use crate::util::{CliError, CliResult, fail, file_name, live_web};
use mirage_core::os::resolve;

/// Where `mirage gateway` looks for a gateway unless told.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8790";
pub const DEFAULT_PORT: u16 = 8790;
pub const DEFAULT_PROXY_PORT: u16 = 8791;

/// Calls to a running gateway's control API.
pub struct Control {
    url: String,
    token: String,
    http: reqwest::Client,
    /// The connection the caller itself runs on, sent so the gateway can refuse a caller under test.
    caller: Option<String>,
}

impl Control {
    /// A client for the gateway at `url`, with the token from `MIRAGE_TOKEN` or the mirage home.
    pub fn new(url: &str) -> CliResult<Control> {
        let vars = process_env();
        let home = mirage_home(&vars);
        let token = load_token(&home, &vars, false)
            .map_err(fail)?
            .ok_or_else(|| fail(format!("no gateway token in {} or MIRAGE_TOKEN; start Mirage or `mirage serve` (if it runs with MIRAGE_TOKEN, set the same here)", token_path(&home).display())))?;
        let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().map_err(fail)?;
        Ok(Control { url: url.trim_end_matches('/').to_owned(), token, http, caller: None })
    }

    /// Calls made as a tool running on connection `caller` (see `mirage_gateway::CALLER_HEADER`).
    pub fn with_caller(mut self, caller: Option<String>) -> Control {
        self.caller = caller;
        self
    }

    /// `method` on `/mirage/api/<path>`, with a JSON body; the reply's JSON.
    pub async fn call(&self, method: Method, path: &str, body: Option<Value>) -> CliResult<Value> {
        let mut request = self.http.request(method, format!("{}/mirage/api/{path}", self.url)).header(TOKEN_HEADER, &self.token);
        if let Some(caller) = &self.caller {
            request = request.header(mirage_gateway::CALLER_HEADER, caller);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response =
            request.send().await.map_err(|e| if e.is_connect() { fail(format!("no gateway at {}; start Mirage or `mirage serve`", self.url)) } else { fail(format!("{}: {e}", self.url)) })?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let data: Option<Value> = serde_json::from_str(&text).ok();
        match data {
            Some(data) if status < 400 => Ok(data),
            data => {
                let detail = data.as_ref().and_then(|d| d.get("error")).and_then(Value::as_str).map(str::to_owned);
                Err(fail(detail.unwrap_or_else(|| format!("{status} from {}: {}", self.url, text.chars().take(200).collect::<String>()))))
            }
        }
    }

    /// Arms `target` with one web of `environment`. `session` goes beside it, as the target's
    /// name, so a gateway from before targets reads the name rather than arming everyone.
    pub async fn arm(&self, environment: &Path, variant: Variant, target: &Target) -> CliResult<Value> {
        let body = json!({"environment": resolve(environment).display().to_string(), "variant": variant.as_str(), "session": target.name(), "target": target});
        self.call(Method::POST, "rules", Some(body)).await
    }

    /// What `name` could name, as the gateway knows it now ([`Gateway::readings`](mirage_gateway::Gateway::readings)).
    pub async fn readings(&self, name: &str) -> CliResult<Vec<Target>> {
        let path = format!("targets?name={}", mirage_core::py::quote(name, ""));
        let answer = self.call(Method::GET, &path, None).await.map_err(|e| match e {
            CliError::Fail(m) if m.contains("no control route") => fail("this gateway is older than attaching by kind, so it can't say what a name is; update it, or arm by kind"),
            e => e,
        })?;
        serde_json::from_value(answer.get("readings").cloned().unwrap_or_default()).map_err(|e| fail(format!("the gateway's readings of {name}: {e}")))
    }

    /// The target `aim` says. A kind given is sent as it is; a name alone is what the gateway's
    /// readings say it is, when they say exactly one thing, and refused otherwise, since a client
    /// under test chooses its own conversation id. `spell` says how the caller names a target.
    pub async fn target(&self, aim: Aim, spell: fn(&Target) -> String) -> CliResult<Target> {
        let name = match aim {
            Aim::Everyone => return Ok(Target::Everyone),
            Aim::Connection(name) => return Ok(Target::Connection { name }),
            Aim::Conversation { id, on } => return Ok(Target::Conversation { name: id, connection: on }),
            Aim::Name(name) => name,
        };
        let mut readings = self.readings(&name).await?;
        match readings.len() {
            1 => Ok(readings.remove(0)),
            0 => Err(fail(format!(
                "the gateway has seen nothing called {name}, so it can't tell a connection from a conversation; say which: {} or {}",
                spell(&Target::Connection { name: name.clone() }),
                spell(&Target::Conversation { name: name.clone(), connection: None })
            ))),
            _ => {
                let each: Vec<String> = readings.iter().map(|t| format!("{} ({})", describe(t), spell(t))).collect();
                Err(fail(format!("{name} could name {}; say which", each.join(", or "))))
            }
        }
    }
}

/// What an attach names, as a command or an operator's tool takes it.
pub enum Aim {
    Everyone,
    /// A name alone: whatever the gateway's readings say it is.
    Name(String),
    Connection(String),
    /// A conversation, on connection `on` or on none.
    Conversation {
        id: String,
        on: Option<String>,
    },
}

/// `target` in words: "connection alpha", "conversation alpha on c".
pub fn describe(target: &Target) -> String {
    match target {
        Target::Everyone => "every connection".into(),
        Target::Connection { name } => format!("connection {name}"),
        Target::Conversation { name, connection: Some(c) } => format!("conversation {name} on {c}"),
        Target::Conversation { name, connection: None } => format!("conversation {name} on no connection"),
    }
}

/// `target` as `mirage gateway arm`'s flags.
fn flags(target: &Target) -> String {
    let shell = clientenv::Shell::native();
    match target {
        Target::Everyone => "no flag".into(),
        Target::Connection { name } => format!("--connection {}", shell.quote(name)),
        Target::Conversation { name, connection: Some(c) } => format!("--conversation {} --on {}", shell.quote(name), shell.quote(c)),
        Target::Conversation { name, connection: None } => format!("--conversation {}", shell.quote(name)),
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub async fn arm(url: &str, environment: &Path, variant: Variant, aim: Aim) -> CliResult {
    let control = Control::new(url)?;
    let target = control.target(aim, flags).await?;
    let rule = control.arm(environment, variant, &target).await?;
    println!("armed {}: {variant} web of {} for {}", s(&rule, "id"), environment.display(), armed_for(&rule, &target));
    Ok(())
}

/// What the gateway says the rule it just armed targets, in words: a conversation asked for on no
/// connection may come back on one. A gateway from before targets answers with none; it armed the
/// name alone and read it itself, so that is said rather than the target asked for.
pub fn armed_for(rule: &Value, asked: &Target) -> String {
    match (rule.get("target").and_then(|t| serde_json::from_value::<Target>(t.clone()).ok()), asked.name()) {
        (Some(target), _) => describe(&target),
        (None, None) => describe(asked),
        (None, Some(name)) => format!("the name {name}, which this gateway (older than attaching by kind) reads itself: mirage gateway status says as what"),
    }
}

pub async fn disarm(url: &str, rule_id: Option<&str>) -> CliResult {
    let path = rule_id.map_or_else(|| "rules".to_owned(), |id| format!("rules/{id}"));
    let result = Control::new(url)?.call(Method::DELETE, &path, None).await?;
    println!("removed {} rule(s)", result.get("removed").cloned().unwrap_or(json!(0)));
    Ok(())
}

/// The gateway's OpenAI upstream as `serve` and `status` print it: its URL, which takes requests
/// with an API key only, where it came from when that is the shell, and where a ChatGPT
/// sign-in's go.
fn openai_upstream_line(url: &str, origin: Option<Origin>) -> String {
    match origin {
        Some(Origin::Shell) => format!("{url} for an API key (the shell's OPENAI_BASE_URL), {CHATGPT_CODEX_URL} for a ChatGPT sign-in"),
        Some(Origin::Chosen) => format!("{url} for an API key, {CHATGPT_CODEX_URL} for a ChatGPT sign-in"),
        // No origin: a gateway from before there was one, which sent every request there.
        None => url.to_owned(),
    }
}

/// `mirage gateway status`: rules, then the sessions the gateway has seen.
pub async fn status(url: &str) -> CliResult {
    let control = Control::new(url)?;
    let info = control.call(Method::GET, "status", None).await?;
    println!("upstream {}", s(&info, "upstream"));
    // Only when the gateway has one: without one, OpenAI requests go to OpenAI's own hosts.
    if let Some(openai) = info.get("openai_upstream").and_then(Value::as_str) {
        let origin = info.get("openai_upstream_origin").and_then(|origin| serde_json::from_value::<Origin>(origin.clone()).ok());
        println!("openai upstream {}", openai_upstream_line(openai, origin));
    }
    // Read as the gateway's own type, so each says what it is; a kind this build doesn't know
    // (a newer gateway) is printed as the gateway sent it.
    for p in info.get("problems").and_then(Value::as_array).into_iter().flatten() {
        match serde_json::from_value::<GatewayProblem>(p.clone()) {
            Ok(p) => println!("problem: {p}"),
            Err(_) => println!("problem: {p}"),
        }
    }
    for r in info.get("rules").and_then(Value::as_array).into_iter().flatten() {
        // What the gateway says the rule targets, so two rules named alike read apart.
        let target = r.get("target").and_then(|t| serde_json::from_value::<Target>(t.clone()).ok());
        let target = target.as_ref().map_or_else(|| r.get("session").and_then(Value::as_str).unwrap_or("every session").to_owned(), describe);
        println!("rule {}: {} {} for {target}", s(r, "id"), s(r, "variant"), file_name(s(r, "environment")));
    }
    let sessions = control.call(Method::GET, "sessions", None).await?;
    for row in sessions.as_array().into_iter().flatten() {
        let armed = row.get("rule").and_then(Value::as_str).map_or_else(|| "pass-through".to_owned(), |r| format!("rule {r}"));
        let n = |k: &str| row.get(k).cloned().unwrap_or(json!(0));
        let prompt: String = s(row, "first_prompt").chars().take(60).collect();
        let id = match row.get("connection").and_then(Value::as_str) {
            Some(c) if c != s(row, "id") => format!("{c}/{}", s(row, "id")),
            _ => s(row, "id").to_owned(),
        };
        println!("{id}  {armed}  {} req, {} served  {}", n("requests"), n("served"), repr(&prompt));
    }
    Ok(())
}

/// The client a connection's setup is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// An Anthropic API client: it is pointed at the gateway by `ANTHROPIC_BASE_URL`.
    Anthropic,
    /// Codex, or another OpenAI API client: Codex by its arguments, the rest by `OPENAI_BASE_URL`.
    Codex,
}

pub struct EnvArgs {
    pub url: String,
    pub session: Option<String>,
    pub environment: Option<PathBuf>,
    pub variant: Option<Variant>,
    pub format: Format,
    pub client: Client,
    pub command: Vec<String>,
    /// `command` is the client itself, to be given what points it at the connection as
    /// arguments, after its name (Codex's `-c`): `mirage codex`.
    pub configure: bool,
}

/// `mirage gateway env`: point a client at the gateway as one session, by running a command with
/// the variables or printing them.
pub async fn env_cmd(args: EnvArgs) -> CliResult {
    if args.variant.is_some() && args.environment.is_none() {
        return Err(CliError::invalid_value("--variant", "only applies with --arm"));
    }
    let session = match &args.session {
        Some(given) => clientenv::check_session(given).map_err(|e| CliError::invalid_value("--session", e))?.to_owned(),
        None => clientenv::new_session(),
    };
    let control = Control::new(&args.url)?;
    let info = control.call(Method::GET, "status", None).await?;
    let mut proxy = info.get("proxy").and_then(Value::as_str).map(str::to_owned);
    let ca = info.get("ca_cert").and_then(Value::as_str).map(str::to_owned);
    let mut files = None;
    let host = mirage_core::urls::urlsplit(&args.url, "").ok().and_then(|u| u.hostname());
    let vars = process_env();
    if proxy.is_none() {
        eprintln!("the gateway runs no HTTPS proxy (--proxy-port 0): pages the client fetches itself reach the real web");
    } else if !clientenv::is_loopback(host.as_deref()) {
        eprintln!("the HTTPS proxy listens on the gateway's loopback only, so a client on another machine can't use it");
        proxy = None;
    } else {
        let Some(ca) = ca.as_deref().filter(|c| Path::new(c).exists()) else {
            // A client can't trust the proxy without its CA, and would fail every HTTPS fetch.
            return Err(fail(format!("no proxy CA at {} yet; it appears once the proxy has started, so try again in a moment", ca.as_deref().unwrap_or("None"))));
        };
        let out = mirage_home(&vars).join("ca").join("clients");
        let (bundle, node) = clientenv::ca_files(Path::new(ca), &clientenv::public_roots(), &out, &vars).map_err(|e| fail(format!("can't write the CA files to {}: {e}", out.display())))?;
        files = Some((bundle.display().to_string(), node.display().to_string()));
    }
    if let Some(environment) = &args.environment {
        let variant = args.variant.unwrap_or(Variant::Tampered);
        let target = Target::Connection { name: session.clone() };
        let rule = control.arm(environment, variant, &target).await?;
        let id = s(&rule, "id");
        eprintln!("armed {id}: {variant} web of {} for {} (mirage gateway disarm {id} when done)", environment.display(), armed_for(&rule, &target));
    } else {
        eprintln!("session {session}: reads what is attached to it, or the real web if nothing is (attach: mirage gateway arm <environment> --connection {session})");
    }
    let existing =
        Existing { headers: vars.get("ANTHROPIC_CUSTOM_HEADERS").map(String::as_str), no_proxy: vars.get("no_proxy").filter(|v| !v.is_empty()).or_else(|| vars.get("NO_PROXY")).map(String::as_str) };
    let (bundle, node) = files.as_ref().map_or((None, None), |(b, n)| (Some(b.as_str()), Some(n.as_str())));
    let bad_session = |e| CliError::invalid_value("--session", e);
    let codex = match args.client {
        Client::Codex => Some(clientenv::Codex::new(&args.url, &session).map_err(bad_session)?),
        Client::Anthropic => None,
    };
    let mut client = match args.client {
        Client::Anthropic => clientenv::client_env(&args.url, &session, proxy.as_deref(), node, bundle, existing),
        Client::Codex => clientenv::codex_env(&args.url, &session, proxy.as_deref(), node, bundle, existing),
    }
    .map_err(bad_session)?;
    if let Some((program, rest)) = args.command.split_first() {
        // A client mirage starts is told its connection whichever API it speaks (`mirage mcp` reads it).
        client.insert(clientenv::CONNECTION_VARIABLE.into(), clientenv::connection_url(&args.url, &session));
        let configured = codex.as_ref().filter(|_| args.configure).map(|codex| codex.args().to_vec()).unwrap_or_default();
        let arguments: Vec<String> = configured.into_iter().chain(rest.iter().cloned()).collect();
        return run_client(program, &arguments, &client).await;
    }
    let Some(codex) = codex else {
        if args.format == Format::Env {
            // Those lines hold variables only; Claude Code's settings go in a home of its own.
            let home = clientenv::ensure_claude_home(&mirage_home(&vars)).map_err(|e| fail(format!("can't make the Claude Code home: {e}")))?;
            eprintln!(
                "Claude Code: also set CLAUDE_CONFIG_DIR={} (its settings.json skips WebFetch's domain preflight), or run claude with --settings '{}'",
                home.display(),
                clientenv::claude_settings()
            );
        }
        println!("{}", clientenv::render(&client, args.format, &session));
        return Ok(());
    };
    if args.format == Format::Env {
        // Those lines hold variables only, and Codex reads its base URL from none of them.
        eprintln!("Codex: also run it with {}, or put this line in its config.toml: {}", codex.typed_args(clientenv::Shell::native()), codex.config_line());
    }
    println!("{}", clientenv::render_codex(&client, args.format, &session, &codex));
    Ok(())
}

/// Runs the client with `env` added. On Unix it replaces this process (`exec`), so the client owns
/// the terminal and its signals. Windows has no `exec`: the client runs as a child found on `PATH`
/// (`claude.exe`, or npm's `claude.cmd`), Ctrl-C is left to it, and its exit code is this one's.
async fn run_client(program: &str, rest: &[String], env: &indexmap::IndexMap<String, String>) -> CliResult {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = mirage_core::os::command(program).args(rest).envs(env).exec();
        Err(fail(format!("can't run {program}: {err}")))
    }
    #[cfg(not(unix))]
    {
        let found = mirage_core::os::which(program, std::env::var_os("PATH").as_deref()).unwrap_or_else(|| program.into());
        // Holding a Ctrl-C listener keeps the console's Ctrl-C from ending this process under the client.
        #[cfg(windows)]
        let _ctrl_c = tokio::signal::windows::ctrl_c().map_err(|e| fail(format!("can't hand Ctrl-C to {program}: {e}")))?;
        let status = tokio::process::Command::from(mirage_core::os::command(&found)).args(rest).envs(env).status().await.map_err(|e| fail(format!("can't run {program}: {e}")))?;
        match status.code() {
            Some(0) => Ok(()),
            code => Err(CliError::Quiet(code.and_then(|c| u8::try_from(c).ok()).unwrap_or(1))),
        }
    }
}

pub struct ServeArgs {
    pub host: String,
    pub port: u16,
    pub upstream: Option<String>,
    pub openai_upstream: Option<String>,
    pub offline: bool,
    pub snapshot_dir: PathBuf,
    pub proxy_port: u16,
}

/// `mirage serve`: the gateway and its HTTPS proxy until Ctrl-C, or until one of them stops.
pub async fn serve(args: ServeArgs) -> CliResult {
    let live = live_web(args.offline)?;
    let vars = process_env();
    let home = mirage_home(&vars);
    let token = load_token(&home, &vars, true).map_err(|e| fail(format!("can't make the control token in {}: {e}", home.display())))?.unwrap_or_default();
    let mut config = GatewayConfig::new(token, home, &args.snapshot_dir);
    config.persist = true;
    config.host = args.host.clone();
    config.port = args.port;
    config.proxy_port = (args.proxy_port != 0).then_some(args.proxy_port);
    config.upstream = args.upstream.clone().unwrap_or_else(|| default_upstream(&vars, args.port));
    // The flag is an upstream chosen on purpose, else the shell's; either takes requests with an
    // API key only (`mirage_gateway::upstream`).
    config.openai_upstream = args.openai_upstream.as_deref().map(OpenAiUpstream::chosen).or_else(|| default_openai_upstream(&vars, args.port));
    config.live = live;
    let upstream = config.upstream.clone();
    let openai_upstream = config.openai_upstream.clone();
    let handle = match Gateway::start(config).await {
        Ok(handle) => handle,
        Err(StartError::Bind { addr, .. }) if args.proxy_port != 0 && addr == format!("127.0.0.1:{}", args.proxy_port) => {
            return Err(fail(format!("port {} is in use; pick another with --proxy-port (0 turns the proxy off)", args.proxy_port)));
        }
        Err(e) => return Err(fail(e)),
    };
    if let (Some(addr), Some(ca)) = (handle.proxy_addr(), handle.ca_cert()) {
        println!("mirage proxy on http://127.0.0.1:{} (loopback only), CA {}", addr.port(), ca.display());
    }
    let host = if args.host.contains(':') { format!("[{}]", args.host) } else { args.host.clone() };
    // Before the gateway's own line, which stays the last: scripts wait for it and read no further.
    if let Some(openai) = &openai_upstream {
        println!("mirage gateway's OpenAI requests (/openai/v1) -> {}", openai_upstream_line(openai.url(), Some(openai.origin())));
    }
    println!("mirage gateway on http://{host}:{} -> {upstream}", handle.addr().port());
    let stopped = tokio::select! {
        reason = handle.stopped() => Some(reason),
        _ = tokio::signal::ctrl_c() => None,
    };
    handle.shutdown().await;
    match stopped {
        // A server stopped on its own: say so and stop, rather than run on with half a gateway.
        Some(reason) => Err(fail(format!("{reason}; the gateway has shut down"))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arm_reports_the_target_the_gateway_answered_with() {
        let asked = Target::Conversation { name: "alpha".into(), connection: None };
        let placed = json!({"id": "r1", "target": {"kind": "conversation", "name": "alpha", "connection": "c"}});
        assert_eq!(armed_for(&placed, &asked), "conversation alpha on c");
        // A gateway from before targets says none: it armed the name alone, and may read it otherwise.
        let older = json!({"id": "r1", "session": "alpha"});
        assert!(armed_for(&older, &asked).starts_with("the name alpha, which this gateway"), "{}", armed_for(&older, &asked));
        assert_eq!(armed_for(&json!({"id": "r1", "session": null}), &Target::Everyone), "every connection");
    }
}
