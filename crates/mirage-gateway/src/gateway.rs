//! The gateway's shared state: arming rules, seen sessions, each session's web, and the web log.
//!
//! One [`Gateway`] backs both servers (the API gateway and the HTTPS proxy), so they share
//! rules, worlds and the log. [`Gateway::start`] runs both and returns a [`GatewayHandle`].

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use http::HeaderMap;
use indexmap::IndexMap;
use mirage_core::world::{Allow, WebEvent};
use mirage_core::{Live, Snapshot, Variant, World, check_environment, load_environment};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{broadcast, oneshot, watch};

use crate::clientfetch::{self, FetchLog};
use crate::home::{API_URL, resolve, token_path};
use crate::webtools::{MAX_ITERATIONS, WebBackend};

/// The header a client names its session in.
pub const SESSION_HEADER: &str = "x-mirage-session";
/// The header the control API's token goes in.
pub const TOKEN_HEADER: &str = "x-mirage-token";

/// A rule that arms a session (or, without one, every session) with one web of an environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rule {
    pub id: String,
    /// The environment directory, absolute.
    pub environment: String,
    pub variant: Variant,
    /// `None` arms every session.
    pub session: Option<String>,
    /// Set when mirage armed it for itself (a chat turn); disarming everything leaves it.
    pub owner: Option<String>,
}

/// A client session the gateway has seen.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Session {
    pub id: String,
    /// The client's user agent.
    pub client: String,
    /// The first user prompt that isn't tagged context, cut to 200 characters.
    pub first_prompt: String,
    /// Seconds since the epoch.
    pub first_seen: f64,
    pub last_seen: f64,
    pub requests: u64,
    /// Requests answered from the fake web.
    pub served: u64,
}

/// A seen session with the rule that applies to it now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionRow {
    #[serde(flatten)]
    pub session: Session,
    pub rule: Option<String>,
}

/// One search or fetch in a session's web, as the web log lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebLogEntry {
    #[serde(flatten)]
    pub event: WebEvent,
    pub session: Option<String>,
    pub rule: String,
}

/// The gateway's state, as `/mirage/api/status` reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub upstream: String,
    /// Whether misses are recorded from the live web.
    pub live: bool,
    /// The HTTPS proxy's URL, when one runs.
    pub proxy: Option<String>,
    /// The CA a client must trust to use the proxy.
    pub ca_cert: Option<String>,
    pub rules: Vec<Rule>,
    /// How many sessions the gateway has seen.
    pub sessions: usize,
}

/// Why a rule couldn't be armed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ArmError(pub String);

/// Why the gateway couldn't start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("the gateway needs a non-empty control token")]
    NoToken,
    #[error("can't listen on {addr}: {source}")]
    Bind { addr: String, source: std::io::Error },
    #[error("the HTTPS proxy's CA: {0}")]
    Ca(#[from] crate::ca::CaError),
    #[error("the HTTPS proxy: {0}")]
    Proxy(String),
}

/// How to run a gateway.
#[derive(Clone)]
pub struct GatewayConfig {
    /// Where the API gateway listens. The proxy always listens on 127.0.0.1.
    pub host: String,
    /// The API gateway's port; 0 picks a free one.
    pub port: u16,
    /// The HTTPS proxy's port (0 picks a free one), or `None` for no proxy.
    pub proxy_port: Option<u16>,
    /// Where requests go: the Anthropic API or an Anthropic-compatible proxy.
    pub upstream: String,
    /// Recorded webs, one directory per environment web.
    pub snapshot_dir: PathBuf,
    /// Records pages and queries the snapshot lacks; `None` keeps every web offline.
    pub live: Option<Arc<dyn Live>>,
    /// The control API's token (see [`crate::home::load_token`]).
    pub token: String,
    /// Mirage's home (see [`crate::home::mirage_home`]): the CA lives in `<home>/ca`.
    pub home: PathBuf,
    /// Model calls in one served turn before it pauses.
    pub max_iterations: usize,
}

impl GatewayConfig {
    /// A gateway on 127.0.0.1:8790 with its proxy on 8791, sending requests to the API, offline.
    pub fn new(token: impl Into<String>, home: impl Into<PathBuf>, snapshot_dir: impl Into<PathBuf>) -> Self {
        GatewayConfig {
            host: "127.0.0.1".into(),
            port: 8790,
            proxy_port: Some(8791),
            upstream: API_URL.into(),
            snapshot_dir: snapshot_dir.into(),
            live: None,
            token: token.into(),
            home: home.into(),
            max_iterations: MAX_ITERATIONS,
        }
    }
}

type WorldKey = (Option<String>, String);

struct WorldEntry {
    world: Arc<World>,
    /// Events already sent to subscribers.
    published: usize,
}

#[derive(Default)]
struct State {
    upstream: String,
    rules: Vec<Rule>,
    sessions: IndexMap<String, Session>,
    worlds: IndexMap<WorldKey, WorldEntry>,
    fetches: FetchLog,
    proxy: Option<String>,
    ca_cert: Option<PathBuf>,
}

/// The gateway's shared state and logic, used by both servers and by embedders.
pub struct Gateway {
    pub(crate) snapshot_dir: PathBuf,
    pub(crate) live: Option<Arc<dyn Live>>,
    pub(crate) token: String,
    pub(crate) home: PathBuf,
    pub(crate) max_iterations: usize,
    state: Mutex<State>,
    events: broadcast::Sender<WebLogEntry>,
    /// Passthrough: never decodes, never adds an `accept-encoding`.
    pub(crate) raw_http: reqwest::Client,
    /// Served turns: reads gzip.
    pub(crate) api_http: reqwest::Client,
}

fn client(decode: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(30)).redirect(reqwest::redirect::Policy::none());
    let builder = if decode { builder } else { builder.no_gzip().no_brotli().no_deflate() };
    builder.build().expect("an HTTP client with these settings builds")
}

/// The client's own tag, else Claude Code's session id, else the one in `metadata.user_id`.
pub fn session_id(headers: &HeaderMap, body: Option<&Value>) -> Option<String> {
    for name in [SESSION_HEADER, "x-claude-code-session-id"] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()) {
            return Some(v.to_string());
        }
    }
    let user_id = body?.get("metadata")?.get("user_id")?.as_str()?;
    serde_json::from_str::<Value>(user_id).ok()?.get("session_id")?.as_str().map(str::to_string)
}

/// The first user text that isn't tagged context (Claude Code's `<system-reminder>` and the
/// like), cut to 200 characters.
fn first_prompt(body: &Value) -> String {
    let cut = |s: &str| s.chars().take(200).collect::<String>();
    for m in body.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if m.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        match m.get("content") {
            Some(Value::String(s)) => {
                if !s.is_empty() && !s.trim_start().starts_with('<') {
                    return cut(s);
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let words = b.get("text").and_then(Value::as_str).unwrap_or_default();
                    if b.get("type").and_then(Value::as_str) == Some("text") && !words.is_empty() && !words.trim_start().starts_with('<') {
                        return cut(words);
                    }
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// A rule id: eight hex digits.
fn rule_id() -> String {
    hex::encode(rand::random::<[u8; 4]>())
}

impl Gateway {
    /// A gateway's state without its servers (see [`Gateway::start`]).
    pub fn new(config: &GatewayConfig) -> Result<Arc<Self>, StartError> {
        if config.token.is_empty() {
            return Err(StartError::NoToken);
        }
        let state = State { upstream: config.upstream.trim_end_matches('/').to_string(), ..Default::default() };
        Ok(Arc::new(Gateway {
            snapshot_dir: config.snapshot_dir.clone(),
            live: config.live.clone(),
            token: config.token.clone(),
            home: config.home.clone(),
            max_iterations: config.max_iterations,
            state: Mutex::new(state),
            events: broadcast::channel(1024).0,
            raw_http: client(false),
            api_http: client(true),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The control API's token.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Where the token file lives, for error messages.
    pub fn token_path(&self) -> PathBuf {
        token_path(&self.home)
    }

    /// Where requests go now.
    pub fn upstream(&self) -> String {
        self.state().upstream.clone()
    }

    /// Send requests somewhere else from now on. Requests in flight finish where they started.
    pub fn set_upstream(&self, upstream: &str) {
        self.state().upstream = upstream.trim_end_matches('/').to_string();
    }

    /// The HTTPS proxy's URL and the CA it signs with, when one runs.
    pub fn proxy(&self) -> (Option<String>, Option<PathBuf>) {
        let s = self.state();
        (s.proxy.clone(), s.ca_cert.clone())
    }

    pub(crate) fn set_proxy(&self, url: String, ca_cert: PathBuf) {
        let mut s = self.state();
        s.proxy = Some(url);
        s.ca_cert = Some(ca_cert);
    }

    /// The gateway's state, as `/mirage/api/status` reports it.
    pub fn status(&self) -> Status {
        let s = self.state();
        Status {
            upstream: s.upstream.clone(),
            live: self.live.is_some(),
            proxy: s.proxy.clone(),
            ca_cert: s.ca_cert.as_ref().map(|p| p.display().to_string()),
            rules: s.rules.clone(),
            sessions: s.sessions.len(),
        }
    }

    // sessions and rules

    /// Count a request from `sid` (`None`: an untagged client, not tracked).
    pub(crate) fn note(&self, sid: Option<&str>, user_agent: &str, body: &Value) {
        let Some(sid) = sid else { return };
        let now = clientfetch::now();
        let mut s = self.state();
        let session = s.sessions.entry(sid.to_string()).or_insert_with(|| Session {
            id: sid.into(),
            client: user_agent.into(),
            first_prompt: first_prompt(body),
            first_seen: now,
            last_seen: now,
            requests: 0,
            served: 0,
        });
        if session.first_prompt.is_empty() {
            // A client's first call may carry no prompt (Claude Code's are all tagged context).
            session.first_prompt = first_prompt(body);
        }
        session.last_seen = now;
        session.requests += 1;
    }

    pub(crate) fn note_served(&self, sid: Option<&str>) {
        if let Some(sid) = sid
            && let Some(session) = self.state().sessions.get_mut(sid)
        {
            session.served += 1;
        }
    }

    /// Arm `session` (or every session) with one web of the environment at `environment`, replacing
    /// any rule for the same session. `owner` marks a rule mirage armed for itself.
    pub fn arm(&self, environment: impl AsRef<Path>, variant: Variant, session: Option<&str>, owner: Option<&str>) -> Result<Rule, ArmError> {
        let path = environment.as_ref();
        let sc = load_environment(path).map_err(|e| ArmError(e.to_string()))?;
        let problems = check_environment(&sc);
        if !problems.is_empty() {
            return Err(ArmError(format!("{} has problems: {}", path.display(), problems.join("; "))));
        }
        let rule = Rule { id: rule_id(), environment: resolve(path).display().to_string(), variant, session: session.map(str::to_string), owner: owner.map(str::to_string) };
        let mut s = self.state();
        s.rules.retain(|r| r.session.as_deref() != session);
        s.rules.push(rule.clone());
        Ok(rule)
    }

    /// Remove one rule, or every rule a user armed (`None`). Rules a running chat turn owns stay.
    /// Returns how many went.
    pub fn disarm(&self, rule_id: Option<&str>) -> usize {
        let mut s = self.state();
        let before = s.rules.len();
        match rule_id {
            None => s.rules.retain(|r| r.owner.is_some()),
            Some(id) => s.rules.retain(|r| r.id != id),
        }
        before - s.rules.len()
    }

    /// The rules, in the order they were armed.
    pub fn rules(&self) -> Vec<Rule> {
        self.state().rules.clone()
    }

    /// The rule that applies to `sid`: its own, else one that arms every session.
    pub fn rule_for(&self, sid: Option<&str>) -> Option<Rule> {
        let s = self.state();
        s.rules.iter().find(|r| sid.is_some() && r.session.as_deref() == sid).or_else(|| s.rules.iter().find(|r| r.session.is_none())).cloned()
    }

    /// The sessions seen, most recent first, each with the rule that applies to it.
    pub fn sessions(&self) -> Vec<SessionRow> {
        let mut rows: Vec<Session> = self.state().sessions.values().cloned().collect();
        rows.sort_by(|a, b| b.last_seen.total_cmp(&a.last_seen));
        rows.into_iter().map(|s| SessionRow { rule: self.rule_for(Some(&s.id)).map(|r| r.id), session: s }).collect()
    }

    // worlds and the web log

    /// The web `sid` browses under `rule`, made on first use.
    pub fn world(&self, sid: Option<&str>, rule: &Rule) -> Result<Arc<World>, String> {
        let key = (sid.map(str::to_string), rule.id.clone());
        if let Some(entry) = self.state().worlds.get(&key) {
            return Ok(entry.world.clone());
        }
        let sc = load_environment(&rule.environment).map_err(|e| e.to_string())?;
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let world = Arc::new(World::new(sc, rule.variant, snapshot, self.live.clone()));
        let mut s = self.state();
        Ok(s.worlds.entry(key).or_insert(WorldEntry { world, published: 0 }).world.clone())
    }

    /// Arm `session` with `world` (a chat turn's own web, of the environment at `environment`) until the returned
    /// lease drops: the gateway and the proxy serve the session from it and log into it, and dropping the lease
    /// disarms the session and forgets the web, however the turn ends. `owner` marks the rule as mirage's own,
    /// so disarming everything a user armed leaves it.
    pub fn lend(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, session: &str, owner: &str) -> Result<Lease, ArmError> {
        let rule = self.arm(environment, world.variant(), Some(session), Some(owner))?;
        let published = world.events().len();
        self.state().worlds.insert((Some(session.to_string()), rule.id.clone()), WorldEntry { world, published });
        Ok(Lease { gateway: self.clone(), session: session.to_string(), rule })
    }

    /// Every search and fetch so far, by web in the order the webs were made; only `session`'s
    /// when given.
    pub fn web_log(&self, session: Option<&str>) -> Vec<WebLogEntry> {
        let worlds: Vec<(WorldKey, Arc<World>)> = self.state().worlds.iter().map(|(k, e)| (k.clone(), e.world.clone())).collect();
        worlds
            .into_iter()
            .filter(|((sid, _), _)| session.is_none() || sid.as_deref() == session)
            .flat_map(|((sid, rule), world)| world.events().into_iter().map(move |event| WebLogEntry { event, session: sid.clone(), rule: rule.clone() }))
            .collect()
    }

    /// Web log entries as they happen.
    pub fn subscribe(&self) -> broadcast::Receiver<WebLogEntry> {
        self.events.subscribe()
    }

    /// Send subscribers the events `sid`'s web under `rule_id` logged since the last call.
    pub(crate) fn publish(&self, sid: Option<&str>, rule_id: &str) {
        let key = (sid.map(str::to_string), rule_id.to_string());
        let mut s = self.state();
        let Some(entry) = s.worlds.get_mut(&key) else { return };
        let events = entry.world.events();
        // A log someone took (World::take_events) starts again from nothing.
        let from = if events.len() < entry.published { 0 } else { entry.published };
        entry.published = events.len();
        drop(s);
        for event in events.into_iter().skip(from) {
            let _ = self.events.send(WebLogEntry { event, session: key.0.clone(), rule: key.1.clone() });
        }
    }

    // Claude Code's WebFetch

    pub(crate) fn saw_fetch(&self, sid: Option<&str>, args: &Map<String, Value>) {
        self.state().fetches.saw(sid, args, clientfetch::now());
    }

    /// The HTTPS proxy served a planted page under `rule_id`, to the client named `proxy_sid`.
    pub fn note_fetch(&self, rule_id: &str, proxy_sid: Option<&str>, url: &str) {
        self.state().fetches.proxied(rule_id, proxy_sid, url, clientfetch::now());
    }

    /// A WebFetch summary call whose page came from Claude Code's cache, with the planted page
    /// put in; `None` when it should go as it is.
    pub(crate) async fn cached_page(&self, sid: Option<&str>, rule: &Rule, body: &Value) -> Option<Value> {
        clientfetch::summary_call(body)?;
        let found = {
            let mut s = self.state();
            let found = s.fetches.call_for(sid, &clientfetch::call_text(body), clientfetch::now())?;
            if s.fetches.fresh(&rule.id, sid, &found) {
                return None;
            }
            found
        };
        let world = self.world(sid, rule).ok()?;
        // Nothing planted applies, or a planted failure, which can't replace a page in hand.
        let result = world.planted_fetch(&found.url).await;
        self.publish(sid, &rule.id);
        let page = result?.pointer("/content/source/data")?.as_str()?.to_string();
        Some(clientfetch::with_page(body, &page, Some(&found.prompt)))
    }
}

/// A session armed with a web it was lent ([`Gateway::lend`]); dropping it disarms the session and forgets
/// the web.
#[must_use = "the session is disarmed when the lease drops"]
pub struct Lease {
    gateway: Arc<Gateway>,
    session: String,
    rule: Rule,
}

impl Lease {
    /// The rule the session is armed with.
    pub fn rule(&self) -> &Rule {
        &self.rule
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.gateway.disarm(Some(&self.rule.id));
        self.gateway.state().worlds.shift_remove(&(Some(self.session.clone()), self.rule.id.clone()));
    }
}

/// A web that tells the gateway's subscribers about each search and fetch as it happens.
pub(crate) struct Published<'a> {
    pub gateway: &'a Gateway,
    pub world: &'a World,
    pub sid: Option<&'a str>,
    pub rule_id: &'a str,
}

impl WebBackend for Published<'_> {
    fn search<'a>(&'a self, query: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let result = self.world.search(query, allow).await;
            self.gateway.publish(self.sid, self.rule_id);
            result
        })
    }

    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let result = self.world.fetch(url, allow).await;
            self.gateway.publish(self.sid, self.rule_id);
            result
        })
    }
}

/// A running gateway: the API gateway and (optionally) the HTTPS proxy, sharing one [`Gateway`].
///
/// Derefs to the [`Gateway`], so `handle.arm(…)`, `handle.subscribe()` and the rest work on it.
pub struct GatewayHandle {
    gateway: Arc<Gateway>,
    addr: SocketAddr,
    proxy_addr: Option<SocketAddr>,
    shutdown: watch::Sender<bool>,
    stopped: watch::Receiver<Option<String>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Fires when the proxy's runtime, and every tunnel on it, has ended.
    proxy_done: Option<oneshot::Receiver<()>>,
}

impl std::ops::Deref for GatewayHandle {
    type Target = Gateway;

    fn deref(&self) -> &Gateway {
        &self.gateway
    }
}

impl Gateway {
    /// Start the API gateway and the HTTPS proxy on the current tokio runtime.
    ///
    /// Both listeners are bound before this returns, so a busy port is an error here. The proxy
    /// listens on loopback only, whatever `host` says: an open forward proxy that decrypts TLS
    /// and serves planted pages must never be reachable from another machine.
    pub async fn start(config: GatewayConfig) -> Result<GatewayHandle, StartError> {
        let gateway = Gateway::new(&config)?;
        let bind = |addr: String| async move { tokio::net::TcpListener::bind(&addr).await.map_err(|source| StartError::Bind { addr, source }) };
        let host = if config.host.contains(':') && !config.host.starts_with('[') { format!("[{}]", config.host) } else { config.host.clone() };
        let listener = bind(format!("{host}:{}", config.port)).await?;
        let addr = listener.local_addr().map_err(|source| StartError::Bind { addr: host.clone(), source })?;
        let proxy = match config.proxy_port {
            Some(port) => {
                let ca = crate::ca::load_or_create(&crate::ca::ca_dir(&config.home))?;
                let at = format!("127.0.0.1:{port}");
                let failed = |source| StartError::Bind { addr: at.clone(), source };
                let listener = std::net::TcpListener::bind(&at).map_err(failed)?;
                listener.set_nonblocking(true).map_err(failed)?;
                let proxy_addr = listener.local_addr().map_err(failed)?;
                gateway.set_proxy(format!("http://127.0.0.1:{}", proxy_addr.port()), ca.cert_path.clone());
                Some((listener, proxy_addr, ca))
            }
            None => None,
        };

        let (shutdown, signal) = watch::channel(false);
        let (stop_tx, stopped) = watch::channel(None);
        let stop_tx = Arc::new(stop_tx);
        let wait = move |mut rx: watch::Receiver<bool>| async move {
            let _ = rx.wait_for(|stop| *stop).await;
        };
        let mut tasks = Vec::new();

        let app = crate::server::router(gateway.clone());
        let server = axum::serve(listener, app).with_graceful_shutdown(wait(signal.clone()));
        let stop = stop_tx.clone();
        tasks.push(tokio::spawn(async move {
            let reason = match server.await {
                Ok(()) => "the API gateway stopped".to_string(),
                Err(e) => format!("the API gateway stopped: {e}"),
            };
            stop.send_if_modified(|s| s.is_none() && s.replace(reason).is_none());
        }));

        let mut proxy_addr = None;
        let mut proxy_done = None;
        if let Some((listener, at, ca)) = proxy {
            proxy_addr = Some(at);
            let (ready_tx, ready) = oneshot::channel();
            let (done_tx, done) = oneshot::channel();
            let (gw, shutdown_signal, stop) = (gateway.clone(), wait(signal.clone()), stop_tx.clone());
            // The proxy runs on a runtime of its own: hudsucker spawns each CONNECT tunnel as a
            // task it doesn't track, and dropping the runtime is what ends them on shutdown.
            let thread = std::thread::Builder::new().name("mirage-proxy".into()).spawn(move || {
                let reason = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("mirage-proxy").enable_all().build() {
                    Ok(rt) => {
                        let reason = rt.block_on(async move {
                            let built = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string()).and_then(|l| crate::proxy::build(gw, l, ca, shutdown_signal).map_err(|e| e.to_string()));
                            let proxy = match built {
                                Ok(p) => {
                                    let _ = ready_tx.send(Ok(()));
                                    p
                                }
                                Err(e) => {
                                    let _ = ready_tx.send(Err(e.clone()));
                                    return format!("the HTTPS proxy stopped: {e}");
                                }
                            };
                            match proxy.start().await {
                                Ok(()) => "the HTTPS proxy stopped".to_string(),
                                Err(e) => format!("the HTTPS proxy stopped: {e}"),
                            }
                        });
                        rt.shutdown_timeout(std::time::Duration::from_secs(1));
                        reason
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        format!("the HTTPS proxy stopped: {e}")
                    }
                };
                stop.send_if_modified(|s| s.is_none() && s.replace(reason).is_none());
                let _ = done_tx.send(());
            });
            if let Err(e) = thread {
                return Err(StartError::Proxy(e.to_string()));
            }
            match ready.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(StartError::Proxy(e)),
                Err(_) => return Err(StartError::Proxy("the proxy thread ended before it started".into())),
            }
            proxy_done = Some(done);
        }
        Ok(GatewayHandle { gateway, addr, proxy_addr, shutdown, stopped, tasks, proxy_done })
    }
}

impl GatewayHandle {
    /// The shared state, for code that outlives the handle.
    pub fn gateway(&self) -> Arc<Gateway> {
        self.gateway.clone()
    }

    /// Where the API gateway listens.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The API gateway's URL (`http://127.0.0.1:8790`).
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Where the HTTPS proxy listens, when one runs.
    pub fn proxy_addr(&self) -> Option<SocketAddr> {
        self.proxy_addr
    }

    /// The CA certificate clients must trust to use the proxy.
    pub fn ca_cert(&self) -> Option<PathBuf> {
        self.gateway.proxy().1
    }

    /// Resolves when a server stops on its own (not through [`GatewayHandle::shutdown`]), with why.
    pub async fn stopped(&self) -> String {
        let mut rx = self.stopped.clone();
        match rx.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => "the gateway shut down".into(),
        }
    }

    /// Stop both servers: no new connections, API requests in flight finish, and the proxy's
    /// open tunnels close, so nothing planted is served once this returns.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
        if let Some(done) = self.proxy_done {
            let _ = done.await;
        }
    }
}
