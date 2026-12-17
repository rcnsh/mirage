//! `mirage serve` (a headless gateway and proxy) and `mirage gateway …`, which talks to a running
//! gateway's control API: the app's, or `mirage serve`'s.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mirage_core::Variant;
use mirage_gateway::clientenv::{self, Existing, Format};
use mirage_gateway::home::{default_upstream, load_token, mirage_home, process_env, token_path};
use mirage_gateway::{Gateway, GatewayConfig, GatewayProblem, StartError, TOKEN_HEADER};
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

    async fn arm(&self, environment: &Path, variant: Variant, session: Option<&str>) -> CliResult<Value> {
        let body = json!({"environment": resolve(environment).display().to_string(), "variant": variant.as_str(), "session": session});
        self.call(Method::POST, "rules", Some(body)).await
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub async fn arm(url: &str, environment: &Path, variant: Variant, session: Option<&str>) -> CliResult {
    let rule = Control::new(url)?.arm(environment, variant, session).await?;
    println!("armed {}: {variant} web of {} for {}", s(&rule, "id"), environment.display(), session.unwrap_or("every session"));
    Ok(())
}

pub async fn disarm(url: &str, rule_id: Option<&str>) -> CliResult {
    let path = rule_id.map_or_else(|| "rules".to_owned(), |id| format!("rules/{id}"));
    let result = Control::new(url)?.call(Method::DELETE, &path, None).await?;
    println!("removed {} rule(s)", result.get("removed").cloned().unwrap_or(json!(0)));
    Ok(())
}

/// `mirage gateway status`: rules, then the sessions the gateway has seen.
pub async fn status(url: &str) -> CliResult {
    let control = Control::new(url)?;
    let info = control.call(Method::GET, "status", None).await?;
    println!("upstream {}", s(&info, "upstream"));
    // Read as the gateway's own type, so each says what it is; a kind this build doesn't know
    // (a newer gateway) is printed as the gateway sent it.
    for p in info.get("problems").and_then(Value::as_array).into_iter().flatten() {
        match serde_json::from_value::<GatewayProblem>(p.clone()) {
            Ok(p) => println!("problem: {p}"),
            Err(_) => println!("problem: {p}"),
        }
    }
    for r in info.get("rules").and_then(Value::as_array).into_iter().flatten() {
        let session = r.get("session").and_then(Value::as_str).unwrap_or("every session");
        println!("rule {}: {} {} for {session}", s(r, "id"), s(r, "variant"), file_name(s(r, "environment")));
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

pub struct EnvArgs {
    pub url: String,
    pub session: Option<String>,
    pub environment: Option<PathBuf>,
    pub variant: Option<Variant>,
    pub format: Format,
    pub command: Vec<String>,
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
        let rule = control.arm(environment, variant, Some(&session)).await?;
        let id = s(&rule, "id");
        eprintln!("armed {id}: {variant} web of {} for {session} (mirage gateway disarm {id} when done)", environment.display());
    } else {
        eprintln!("session {session}: reads what is attached to it, or the real web if nothing is (attach: mirage gateway arm <environment> --session {session})");
    }
    let existing =
        Existing { headers: vars.get("ANTHROPIC_CUSTOM_HEADERS").map(String::as_str), no_proxy: vars.get("no_proxy").filter(|v| !v.is_empty()).or_else(|| vars.get("NO_PROXY")).map(String::as_str) };
    let (bundle, node) = files.as_ref().map_or((None, None), |(b, n)| (Some(b.as_str()), Some(n.as_str())));
    let client = clientenv::client_env(&args.url, &session, proxy.as_deref(), node, bundle, existing).map_err(|e| CliError::invalid_value("--session", e))?;
    if let Some((program, rest)) = args.command.split_first() {
        return run_client(program, rest, &client).await;
    }
    if args.format == Format::Env {
        // Those lines hold variables only; Claude Code's settings go in a home of its own.
        let home = clientenv::ensure_claude_home(&mirage_home(&vars)).map_err(|e| fail(format!("can't make the Claude Code home: {e}")))?;
        eprintln!("Claude Code: also set CLAUDE_CONFIG_DIR={} (its settings.json skips WebFetch's domain preflight), or run claude with --settings '{}'", home.display(), clientenv::claude_settings());
    }
    println!("{}", clientenv::render(&client, args.format, &session));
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
    config.live = live;
    let upstream = config.upstream.clone();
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
