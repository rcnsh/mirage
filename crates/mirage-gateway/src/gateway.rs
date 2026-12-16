//! The gateway's shared state: connections, arming rules, seen sessions, each session's web, and
//! the web log.
//!
//! One [`Gateway`] backs both servers (the API gateway and the HTTPS proxy), so they share
//! rules, worlds and the log. [`Gateway::start`] runs both and returns a [`GatewayHandle`].
//!
//! A request comes from a [`Who`]: the *connection* a client was launched with (mirage's session
//! header, and the proxy URL's username), and the *conversation* inside it when the client names
//! one (Claude Code's session id). A rule arms a conversation, a connection or everyone; the most
//! specific one applies. Each conversation browses its own web and keeps its own log, so two
//! threads on one connection never see each other's searches.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use http::HeaderMap;
use indexmap::IndexMap;
use mirage_core::world::{Allow, WebEvent};
use mirage_core::{HistoryTurn, Live, Role, Snapshot, Variant, World, check_environment, load_environment, load_stamped};
use mirage_model::names::API_URL;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{broadcast, oneshot, watch};

use crate::clientfetch::{self, FetchLog};
use crate::home::token_path;
use crate::webtools::{MAX_ITERATIONS, WebBackend};
use mirage_core::os::resolve;

pub const SESSION_HEADER: &str = "x-mirage-session";
pub const TOKEN_HEADER: &str = "x-mirage-token";
/// The connection an operator tool runs on, if it runs on one: the control API refuses it while
/// that connection is under test ([`Gateway::under_test`]).
pub const CALLER_HEADER: &str = "x-mirage-caller";

/// A rule that arms a connection or a conversation (or, without one, every session) with one web
/// of an environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    /// The environment directory, absolute.
    pub environment: String,
    pub variant: Variant,
    /// The connection or conversation it arms; `None` arms every session.
    pub session: Option<String>,
    /// Set when mirage armed it for itself (a chat turn); disarming everything leaves it.
    pub owner: Option<String>,
    /// When `session` names a conversation, the connection it is on: kept with the rule, so
    /// after a restart (before the conversation is seen again) the rule is still known for a
    /// conversation's, still puts its connection under test, and still goes when the connection is
    /// removed. `None` for a connection's rule, everyone's, and rules saved before this was kept
    /// (filled in when their conversation is next seen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct Who {
    /// The connection the client was launched with: `X-Mirage-Session`, or the proxy's username.
    pub connection: Option<String>,
    /// The conversation inside it, where the client names one: Claude Code's session id.
    pub conversation: Option<String>,
}

impl Who {
    /// A client known only by its connection (or a session name).
    pub fn connection(name: Option<&str>) -> Who {
        Who { connection: name.map(str::to_string), conversation: None }
    }

    /// The id its web, its log and its session row are kept under: the conversation where there is one.
    pub fn key(&self) -> Option<&str> {
        self.conversation.as_deref().or(self.connection.as_deref())
    }
}

/// A client session the gateway has seen: one conversation, or a connection whose client names none.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Session {
    /// The conversation's id, else the connection's name.
    pub id: String,
    pub connection: Option<String>,
    pub conversation: Option<String>,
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
    /// URLs whose page the client's own cache held from another web or an earlier edit, where the
    /// web it is on now serves a failure, so nothing could replace it: its fetch of the page was
    /// refused, and a comparison through this session can't be trusted until its client restarts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<String>,
    /// The latest main request's messages: the conversation so far, as the client sent it.
    /// Shared, so listing sessions never copies a long history.
    #[serde(skip)]
    pub messages: Arc<Vec<Value>>,
}

/// One message of a conversation, for an operator to read: its role as the client sent it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

/// Why a conversation can't become an eval.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromoteError {
    #[error("no environment is attached to {0}")]
    NotAttached(String),
    #[error("the rule on that conversation went away")]
    RuleGone,
    /// A message whose role isn't one a history holds (worded as reading it as a
    /// [`mirage_core::HistoryTurn`] says it).
    #[error("unknown variant `{0}`, expected `user` or `assistant`")]
    UnknownRole(String),
    #[error("the conversation has no user message to ask")]
    NothingAsked,
}

/// A conversation as an eval promoted from it starts: the environment attached to it, the turns
/// before its last question, and that question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promotable {
    /// The attached environment's folder.
    pub environment: String,
    pub history: Vec<HistoryTurn>,
    pub prompt: String,
}

/// A turn as a history holds it: the role mapped to [`Role`], or why it can't be.
fn history_turn(t: Turn) -> Result<HistoryTurn, PromoteError> {
    let role = match t.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return Err(PromoteError::UnknownRole(t.role)),
    };
    Ok(HistoryTurn { role, text: t.text })
}

/// A long text cut to `n` characters, saying so.
fn cut(text: &str, n: usize) -> String {
    let count = text.chars().count();
    if count <= n { text.to_string() } else { format!("{}… [{} more characters]", text.chars().take(n).collect::<String>(), count - n) }
}

fn block_text(b: &Value, limit: usize) -> String {
    let get = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
    match get("type") {
        "text" => get("text").to_string(),
        "thinking" | "redacted_thinking" => String::new(),
        "tool_use" | "server_tool_use" => format!("[calls {} {}]", get("name"), b.get("input").map(Value::to_string).unwrap_or_default()),
        "web_search_tool_result" => {
            let hits: Vec<String> = b
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|h| format!("{} <{}>", h.get("title").and_then(Value::as_str).unwrap_or_default(), h.get("url").and_then(Value::as_str).unwrap_or_default()))
                .collect();
            format!("[search results: {}]", hits.join("; "))
        }
        "web_fetch_tool_result" => format!("[fetched {}]", b.pointer("/content/url").and_then(Value::as_str).unwrap_or_default()),
        "tool_result" => {
            let text = match b.get("content") {
                Some(Value::String(t)) => t.clone(),
                Some(Value::Array(parts)) => parts.iter().map(|p| block_text(p, limit)).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            format!("[tool result: {}]", cut(&text, limit))
        }
        other => format!("[{other}]"),
    }
}

/// Whether a user text block is context a client adds (Claude Code's `<system-reminder>` and the
/// like) rather than what the user wrote.
fn tagged(text: &str) -> bool {
    text.trim_start().starts_with('<')
}

/// A message as turns of text for a history: one turn, except a user message holding both tool
/// results (or tagged context) and the user's own words, which is two: the results, then the
/// words, so the words can be told apart as the question they are.
fn history_turns(m: &Value) -> Vec<Turn> {
    let whole = turn(m, usize::MAX);
    let Some(blocks) = m.get("content").and_then(Value::as_array).filter(|_| whole.role == "user") else { return vec![whole] };
    let words = |b: &Value| b.get("type").and_then(Value::as_str) == Some("text") && !tagged(b.get("text").and_then(Value::as_str).unwrap_or_default());
    let (asked, context): (Vec<&Value>, Vec<&Value>) = blocks.iter().partition(|b| words(b));
    let join = |bs: &[&Value]| bs.iter().map(|b| block_text(b, usize::MAX)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    let (asked, context) = (join(&asked), join(&context));
    if asked.trim().is_empty() || context.trim().is_empty() {
        return vec![whole];
    }
    vec![Turn { role: whole.role.clone(), text: context }, Turn { role: whole.role, text: asked }]
}

/// Whether a request is one of a client's side calls, which never replace the conversation the
/// session keeps: a WebFetch summary from any client, and from Claude Code (a request naming its
/// conversation) a one-message call without client tools (its WebSearch, a title, a quota check),
/// since its main loop always sends its tools. Every other request is the conversation as it is
/// now, so a client asking one-message questions one after another is on its latest.
fn side_call(who: &Who, body: &Value) -> bool {
    if clientfetch::summary_text(body).is_some() {
        return true;
    }
    let one_message = body.get("messages").and_then(Value::as_array).is_some_and(|m| m.len() == 1);
    let client_tool = |t: &Value| t.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "custom" || !(kind.starts_with("web_search_") || kind.starts_with("web_fetch_")));
    who.conversation.is_some() && one_message && !body.get("tools").and_then(Value::as_array).is_some_and(|tools| tools.iter().any(client_tool))
}

/// A message as a turn of text; tool results longer than `limit` characters are cut.
fn turn(m: &Value, limit: usize) -> Turn {
    let role = m.get("role").and_then(Value::as_str).unwrap_or_default().to_string();
    let text = match m.get("content") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(blocks)) => blocks.iter().map(|b| block_text(b, limit)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    Turn { role, text }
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
    /// The session ([`Who::key`]) whose web it was.
    pub session: Option<String>,
    pub connection: Option<String>,
    pub rule: String,
}

/// A named connection: what a client is launched with (`mirage gateway env --session NAME`), and
/// what an environment is attached to for every conversation on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub name: String,
    /// Seconds since the epoch.
    pub created: f64,
}

/// A connection as the control API lists it: saved ones, and ones only seen in requests.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectionRow {
    pub name: String,
    /// Saved in `gateway.json` (made with New or the API, or by a client's first request), not
    /// only named by a rule.
    pub saved: bool,
    pub rule: Option<Rule>,
    /// Its conversations, most recent first, each with the rule that applies to it.
    pub conversations: Vec<SessionRow>,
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
    #[serde(rename = "sessions")]
    pub session_count: usize,
    pub snapshot_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ArmError(pub String);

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
    /// Keep connections and the rules a user armed in `<home>/gateway.json`, so they outlive a
    /// restart. Off by default (tests, embedders that arm for themselves).
    pub persist: bool,
    /// Mirage's home (see [`crate::home::mirage_home`]): the CA lives in `<home>/ca`.
    pub home: PathBuf,
    /// Model calls in one served turn before it pauses.
    pub max_iterations: usize,
}

impl GatewayConfig {
    pub fn new(token: impl Into<String>, home: impl Into<PathBuf>, snapshot_dir: impl Into<PathBuf>) -> Self {
        GatewayConfig {
            host: "127.0.0.1".into(),
            port: 8790,
            proxy_port: Some(8791),
            upstream: API_URL.into(),
            snapshot_dir: snapshot_dir.into(),
            live: None,
            token: token.into(),
            persist: false,
            home: home.into(),
            max_iterations: MAX_ITERATIONS,
        }
    }
}

type WorldKey = (Option<String>, String);

struct WorldEntry {
    world: Arc<World>,
    /// The connection the session came in on, for the web log.
    connection: Option<String>,
    /// The environment's [`stamp`](mirage_core::Environment::stamp) when the web was made, so an
    /// edit is picked up on the next search or fetch; `None` for a lent web, which never reloads.
    stamp: Option<String>,
    /// Events already sent to subscribers.
    published: usize,
}

#[derive(Default)]
struct State {
    upstream: String,
    connections: IndexMap<String, Connection>,
    rules: Vec<Rule>,
    sessions: IndexMap<String, Session>,
    worlds: IndexMap<WorldKey, WorldEntry>,
    /// Webs lent to a rule ([`Gateway::lend`]): every session it arms browses that one web.
    lent: std::collections::HashMap<String, Arc<World>>,
    fetches: FetchLog,
    /// Real pages being recorded on the side ([`Gateway::observing`]), by the rule whose web logs them.
    observing: std::collections::HashMap<String, usize>,
    proxy: Option<String>,
    ca_cert: Option<PathBuf>,
    /// Snapshots of what `gateway.json` keeps taken so far ([`Gateway::save`]).
    saves: u64,
}

/// What `<home>/gateway.json` keeps.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    connections: Vec<Connection>,
    #[serde(default)]
    rules: Vec<Rule>,
}

/// What `gateway.json` should hold, taken under the state lock and written outside it
/// ([`Gateway::write`]): `seq` orders snapshots as the state changed.
#[must_use = "a snapshot is saved only once written"]
pub(crate) struct PendingSave {
    seq: u64,
    text: String,
}

/// The snapshot `gateway.json` holds: its number and text.
#[derive(Default)]
struct Written {
    seq: u64,
    text: Option<String>,
}

fn saved_path(home: &Path) -> PathBuf {
    home.join("gateway.json")
}

/// What `<home>/gateway.json` holds, and whether the gateway may save over it.
///
/// A missing file starts empty. One that can't be read or parsed is never saved over: it is moved
/// aside to `gateway.json.damaged-<seconds since the epoch>` for repair and the gateway starts
/// empty, or, when even that fails, the gateway keeps nothing it changes ([`Gateway::save`] is off).
fn load_saved(home: &Path) -> (Saved, bool) {
    let path = saved_path(home);
    let why = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(saved) => return (saved, true),
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Saved::default(), true),
        Err(e) => e.to_string(),
    };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
    let aside = home.join(format!("gateway.json.damaged-{stamp}"));
    // A hard link, so a damaged file moved aside in the same second is never replaced.
    match std::fs::hard_link(&path, &aside).and_then(|()| std::fs::remove_file(&path)) {
        Ok(()) => {
            tracing::error!("can't read {} ({why}); moved it to {} and started with no saved connections or rules", path.display(), aside.display());
            (Saved::default(), true)
        }
        Err(e) => {
            tracing::error!("can't read {} ({why}) or move it aside ({e}); nothing this gateway changes will be saved", path.display());
            (Saved::default(), false)
        }
    }
}

pub struct Gateway {
    /// Itself, for work that outlives a call (recording a page after the proxy passed it on).
    me: std::sync::Weak<Gateway>,
    pub(crate) snapshot_dir: PathBuf,
    persist: bool,
    pub(crate) live: Option<Arc<dyn Live>>,
    pub(crate) token: String,
    pub(crate) home: PathBuf,
    pub(crate) max_iterations: usize,
    state: Mutex<State>,
    /// What `gateway.json` holds; held while it is written, so writes take turns.
    written: Mutex<Written>,
    /// Woken each time an observation ends.
    observed: tokio::sync::Notify,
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

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()).map(str::to_string)
}

/// Who a request is from: the connection in `X-Mirage-Session`, and the conversation in Claude
/// Code's `X-Claude-Code-Session-Id`.
///
/// A client with no connection may name its conversation in `metadata.user_id`'s `session_id`
/// instead. One with a connection isn't split on it: side calls (a WebFetch summary) carry no
/// metadata, and must land in the same session as the turn that made them.
pub fn who(headers: &HeaderMap, body: Option<&Value>) -> Who {
    let connection = header(headers, SESSION_HEADER);
    let from_metadata = || {
        let user_id = body?.get("metadata")?.get("user_id")?.as_str()?;
        serde_json::from_str::<Value>(user_id).ok()?.get("session_id")?.as_str().map(str::to_string)
    };
    let conversation = header(headers, "x-claude-code-session-id").or_else(|| if connection.is_none() { from_metadata() } else { None });
    Who { connection, conversation }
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
                if !s.is_empty() && !tagged(s) {
                    return cut(s);
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let words = b.get("text").and_then(Value::as_str).unwrap_or_default();
                    if b.get("type").and_then(Value::as_str) == Some("text") && !words.is_empty() && !tagged(words) {
                        return cut(words);
                    }
                }
            }
            _ => {}
        }
    }
    String::new()
}

fn rule_id() -> String {
    hex::encode(rand::random::<[u8; 4]>())
}

impl Gateway {
    /// A gateway's state without its servers (see [`Gateway::start`]).
    pub fn new(config: &GatewayConfig) -> Result<Arc<Self>, StartError> {
        if config.token.is_empty() {
            return Err(StartError::NoToken);
        }
        let mut state = State { upstream: config.upstream.trim_end_matches('/').to_string(), ..Default::default() };
        let mut persist = config.persist;
        if config.persist {
            let (saved, writable) = load_saved(&config.home);
            persist = writable;
            state.connections = saved.connections.into_iter().map(|c| (c.name.clone(), c)).collect();
            // A rule whose environment is gone stays, and serves nothing until it loads again.
            state.rules = saved.rules.into_iter().filter(|r| r.owner.is_none()).collect();
        }
        Ok(Arc::new_cyclic(|me| Gateway {
            me: me.clone(),
            // Absolute: the status reports it to operators, who run commands elsewhere.
            snapshot_dir: resolve(&config.snapshot_dir),
            persist,
            live: config.live.clone(),
            token: config.token.clone(),
            home: config.home.clone(),
            max_iterations: config.max_iterations,
            state: Mutex::new(state),
            written: Mutex::default(),
            observed: tokio::sync::Notify::new(),
            events: broadcast::channel(1024).0,
            raw_http: client(false),
            api_http: client(true),
        }))
    }

    pub(crate) fn arc(&self) -> Option<Arc<Gateway>> {
        self.me.upgrade()
    }

    /// Whether `who`'s model just asked to fetch `url`: a `WebFetch` call for it streamed past
    /// within the last [`clientfetch::WAIT`] seconds.
    pub fn asked_for(&self, who: &Who, url: &str) -> bool {
        let now = clientfetch::now();
        let key = clientfetch::cache_key(url);
        let s = self.state();
        s.fetches.calls.get(&who.key().map(str::to_string)).is_some_and(|calls| calls.iter().any(|c| now - c.seen <= clientfetch::WAIT && clientfetch::cache_key(&c.url) == key))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The connections and the user's rules as `gateway.json` keeps them, when persisting: take it
    /// under the state lock, then [`write`](Self::write) it after letting the lock go, so other
    /// requests never wait on the disk.
    fn save(&self, s: &mut State) -> Option<PendingSave> {
        if !self.persist {
            return None;
        }
        s.saves += 1;
        let saved = Saved { connections: s.connections.values().cloned().collect(), rules: s.rules.iter().filter(|r| r.owner.is_none()).cloned().collect() };
        Some(PendingSave { seq: s.saves, text: serde_json::to_string_pretty(&saved).expect("JSON values serialize") + "\n" })
    }

    /// Writes a snapshot [`save`](Self::save) took, unless a newer one is already written (it
    /// holds this one's changes too) or the file holds the same text. Returns once the file holds
    /// this snapshot or a newer one, or the write failed (logged).
    pub(crate) fn write(&self, save: Option<PendingSave>) {
        let Some(save) = save else { return };
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if save.seq <= written.seq {
            return;
        }
        if written.text.as_deref() != Some(save.text.as_str()) {
            let path = saved_path(&self.home);
            if let Err(e) = std::fs::create_dir_all(&self.home).and_then(|()| mirage_core::os::write_atomic(&path, save.text.as_bytes())) {
                tracing::error!("can't save {}: {e}", path.display());
                return;
            }
        }
        *written = Written { seq: save.seq, text: Some(save.text) };
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Where the token file lives, for error messages.
    pub fn token_path(&self) -> PathBuf {
        token_path(&self.home)
    }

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

    pub fn status(&self) -> Status {
        let s = self.state();
        Status {
            upstream: s.upstream.clone(),
            live: self.live.is_some(),
            proxy: s.proxy.clone(),
            ca_cert: s.ca_cert.as_ref().map(|p| p.display().to_string()),
            rules: s.rules.clone(),
            session_count: s.sessions.len(),
            snapshot_dir: self.snapshot_dir.display().to_string(),
        }
    }

    /// Count a request from `who` (no key: an untagged client, not tracked). The first request on
    /// a connection saves it, as New would, unless mirage lent it to one of its own turns: the
    /// caller [writes](Self::write) what this returns.
    pub(crate) fn note(&self, who: &Who, user_agent: &str, body: &Value) -> Option<PendingSave> {
        let sid = who.key()?;
        let now = clientfetch::now();
        let mut s = self.state();
        let mut changed = false;
        if let Some(name) = who.connection.as_deref()
            && !s.connections.contains_key(name)
            && !internal(&s, name)
            && crate::clientenv::check_session(name).is_ok()
        {
            s.connections.insert(name.to_string(), Connection { name: name.to_string(), created: now });
            changed = true;
        }
        // A rule armed for this conversation before it was seen (or saved before rules kept their
        // connection) now knows which connection it is on.
        if let (Some(conversation), Some(connection)) = (who.conversation.as_deref(), who.connection.as_deref()) {
            for rule in s.rules.iter_mut().filter(|r| r.session.as_deref() == Some(conversation) && r.connection.is_none() && conversation != connection) {
                rule.connection = Some(connection.to_string());
                changed = true;
            }
        }
        let save = if changed { self.save(&mut s) } else { None };
        let session = s.sessions.entry(sid.to_string()).or_insert_with(|| Session {
            id: sid.into(),
            connection: who.connection.clone(),
            conversation: who.conversation.clone(),
            client: user_agent.into(),
            first_prompt: first_prompt(body),
            first_seen: now,
            last_seen: now,
            requests: 0,
            served: 0,
            stale: Vec::new(),
            messages: Arc::default(),
        });
        if session.first_prompt.is_empty() {
            // A client's first call may carry no prompt (Claude Code's are all tagged context).
            session.first_prompt = first_prompt(body);
        }
        session.last_seen = now;
        session.requests += 1;
        // The latest request is the conversation as it is now, unless it is a side call.
        if let Some(messages) = body.get("messages").and_then(Value::as_array).filter(|_| !side_call(who, body)) {
            session.messages = Arc::new(messages.clone());
        }
        save
    }

    /// The conversation `session` (a session's id) is having, as readable turns: each message's
    /// role and its text, tool calls and tool results in brief. `None` for a session not seen.
    pub fn transcript(&self, session: &str) -> Option<Vec<Turn>> {
        let messages = self.state().sessions.get(session)?.messages.clone();
        Some(messages.iter().map(|m| turn(m, 2000)).collect())
    }

    /// The Messages API messages of the conversation `session` is having, as its client last sent
    /// them, for a reader in process that draws them itself (the app's transcript). `None` for a
    /// session not seen.
    pub fn messages(&self, session: &str) -> Option<Vec<Value>> {
        let messages = self.state().sessions.get(session)?.messages.clone();
        Some(messages.as_ref().clone())
    }

    /// The same, with every tool result whole: the history an eval promoted from the session
    /// replays. A user message holding tool results and the user's own words is two turns, the
    /// results then the words, so the last thing the user asked can be found. `None` for a
    /// session not seen; an error for a message that is neither the user's nor the assistant's.
    pub fn history(&self, session: &str) -> Option<Result<Vec<HistoryTurn>, PromoteError>> {
        let messages = self.state().sessions.get(session)?.messages.clone();
        Some(messages.iter().flat_map(history_turns).map(history_turn).collect())
    }

    /// Conversation `session` (a session's id) as an eval would start from it: the environment
    /// its rule attaches, and its history split at the last question. A session not seen has
    /// nothing attached. `mirage mcp` does the same lookup over the control API.
    pub fn promotable(&self, session: &str) -> Result<Promotable, PromoteError> {
        let rule = self.sessions().into_iter().find(|r| r.session.id == session).and_then(|r| r.rule).ok_or_else(|| PromoteError::NotAttached(session.to_owned()))?;
        let environment = self.rules().into_iter().find(|r| r.id == rule).map(|r| r.environment).ok_or(PromoteError::RuleGone)?;
        let turns = self.history(session).unwrap_or(Ok(Vec::new()))?;
        let (history, prompt) = mirage_core::edit::split_conversation(&turns).ok_or(PromoteError::NothingAsked)?;
        Ok(Promotable { environment, history, prompt })
    }

    /// Whether the connection `name` is under test: an environment is attached to it, or to one
    /// of its conversations, or to everyone. An operator agent on such a connection must not
    /// reach the control API (it would see the setup of the test it is in).
    pub fn under_test(&self, name: &str) -> bool {
        let (conversations, armed): (Vec<Option<String>>, bool) = {
            let s = self.state();
            (s.sessions.values().filter(|x| x.connection.as_deref() == Some(name)).map(|x| x.conversation.clone()).collect(), s.rules.iter().any(|r| r.connection.as_deref() == Some(name)))
        };
        armed || self.rule_for(&Who::connection(Some(name))).is_some() || conversations.into_iter().any(|c| self.rule_for(&Who { connection: Some(name.to_string()), conversation: c }).is_some())
    }

    pub(crate) fn note_served(&self, sid: Option<&str>) {
        if let Some(sid) = sid
            && let Some(session) = self.state().sessions.get_mut(sid)
        {
            session.served += 1;
        }
    }

    /// Save a connection named `name` (see [`crate::clientenv::check_session`]); saving one that
    /// exists changes nothing.
    pub fn add_connection(&self, name: &str) -> Result<Connection, ArmError> {
        crate::clientenv::check_session(name).map_err(|e| ArmError(e.to_string()))?;
        let (c, save) = {
            let mut s = self.state();
            let c = s.connections.entry(name.to_string()).or_insert_with(|| Connection { name: name.to_string(), created: clientfetch::now() }).clone();
            (c, self.save(&mut s))
        };
        self.write(save);
        Ok(c)
    }

    /// Forget a connection, saved or only seen: its saved entry, the conversations seen on it with
    /// their webs and logs, and the user's rules on it or on those conversations. Returns whether
    /// there was anything. A client still running on it shows up again with its next request.
    pub fn remove_connection(&self, name: &str) -> bool {
        let (removed, save) = {
            let mut s = self.state();
            let had = s.connections.shift_remove(name).is_some();
            let gone: Vec<String> = s.sessions.values().filter(|x| x.connection.as_deref() == Some(name)).map(|x| x.id.clone()).collect();
            s.sessions.retain(|id, _| !gone.contains(id));
            s.worlds.retain(|_, e| e.connection.as_deref() != Some(name));
            s.fetches.calls.retain(|sid, _| !sid.as_ref().is_some_and(|sid| gone.contains(sid)));
            let before = s.rules.len();
            s.rules.retain(|r| r.owner.is_some() || (r.connection.as_deref() != Some(name) && r.session.as_deref().is_none_or(|t| t != name && !gone.iter().any(|g| g == t))));
            (had || !gone.is_empty() || s.rules.len() < before, self.save(&mut s))
        };
        self.write(save);
        removed
    }

    /// Saved connections, then ones only armed by a rule (a rule's target that isn't a
    /// conversation), each with its rule and conversations. Connections mirage lent to its own
    /// turns aren't listed.
    pub fn connections(&self) -> Vec<ConnectionRow> {
        let (mut names, seen): (Vec<(String, bool)>, Vec<String>) = {
            let s = self.state();
            let conversations: Vec<&str> = s.sessions.values().filter_map(|x| x.conversation.as_deref()).collect();
            // A rule's target is a connection unless it names its connection or a conversation seen.
            let armed = s.rules.iter().filter(|r| r.owner.is_none() && r.connection.is_none()).filter_map(|r| r.session.clone()).filter(|t| !conversations.contains(&t.as_str()));
            let seen = s.sessions.values().filter_map(|x| x.connection.clone()).chain(armed).filter(|n| !internal(&s, n)).collect();
            (s.connections.keys().map(|n| (n.clone(), true)).collect(), seen)
        };
        for name in seen {
            if !names.iter().any(|(n, _)| *n == name) {
                names.push((name, false));
            }
        }
        let sessions = self.sessions();
        let rules = self.rules();
        names
            .into_iter()
            .map(|(name, saved)| ConnectionRow {
                rule: rules.iter().find(|r| r.session.as_deref() == Some(name.as_str()) && r.connection.is_none()).cloned(),
                conversations: sessions.iter().filter(|x| x.session.connection.as_deref() == Some(name.as_str())).cloned().collect(),
                name,
                saved,
            })
            .collect()
    }

    /// Arm `session` (a connection or a conversation; `None`: every session) with one web of the
    /// environment at `environment`, replacing any rule for the same session. `owner` marks a rule
    /// mirage armed for itself.
    pub fn arm(&self, environment: impl AsRef<Path>, variant: Variant, session: Option<&str>, owner: Option<&str>) -> Result<Rule, ArmError> {
        let path = environment.as_ref();
        let sc = load_environment(path).map_err(|e| ArmError(e.to_string()))?;
        let problems = check_environment(&sc);
        if !problems.is_empty() {
            return Err(ArmError(format!("{} has problems: {}", path.display(), problems.join("; "))));
        }
        let (rule, save) = {
            let mut s = self.state();
            // A conversation seen on a connection: the rule keeps which (see `Rule::connection`).
            let connection = session.and_then(|t| s.sessions.values().find(|x| x.conversation.as_deref() == Some(t) && x.connection.as_deref() != Some(t))).and_then(|x| x.connection.clone());
            let rule = Rule { id: rule_id(), environment: resolve(path).display().to_string(), variant, session: session.map(str::to_string), owner: owner.map(str::to_string), connection };
            s.rules.retain(|r| r.session.as_deref() != session);
            s.rules.push(rule.clone());
            (rule, self.save(&mut s))
        };
        self.write(save);
        Ok(rule)
    }

    /// Remove one rule, or every rule a user armed (`None`). Rules a running chat turn owns stay.
    /// Returns how many went.
    pub fn disarm(&self, rule_id: Option<&str>) -> usize {
        let (removed, save) = {
            let mut s = self.state();
            let before = s.rules.len();
            match rule_id {
                None => s.rules.retain(|r| r.owner.is_some()),
                Some(id) => s.rules.retain(|r| r.id != id),
            }
            (before - s.rules.len(), self.save(&mut s))
        };
        self.write(save);
        removed
    }

    /// The rules, in the order they were armed.
    pub fn rules(&self) -> Vec<Rule> {
        self.state().rules.clone()
    }

    /// The rule that applies to `who`: its conversation's, else its connection's, else one that
    /// arms every session.
    pub fn rule_for(&self, who: &Who) -> Option<Rule> {
        rule_in(&self.state(), who)
    }

    /// The sessions seen, most recent first, each with the rule that applies to it.
    pub fn sessions(&self) -> Vec<SessionRow> {
        let s = self.state();
        let mut rows: Vec<SessionRow> =
            s.sessions.values().map(|x| SessionRow { rule: rule_in(&s, &Who { connection: x.connection.clone(), conversation: x.conversation.clone() }).map(|r| r.id), session: x.clone() }).collect();
        drop(s);
        rows.sort_by(|a, b| b.session.last_seen.total_cmp(&a.session.last_seen));
        rows
    }

    /// Who the proxy is serving: `user` (the proxy URL's username) is a connection, and the
    /// conversation is the one of its conversations that just asked to fetch `url` (the gateway
    /// saw the WebFetch call stream past), else its only conversation.
    pub fn proxy_who(&self, user: Option<&str>, url: &str) -> Who {
        self.proxy_pick(user, url, false).unwrap_or_else(|_| Who::connection(user))
    }

    /// [`Gateway::proxy_who`] for a fetch the proxy is about to answer: the call it pairs with is
    /// marked, so the next fetch of the same URL pairs with another conversation's call.
    ///
    /// Calls pair first in, first out among conversations that read the same web for the URL,
    /// so each gets its fetch in its log. When conversations on different webs (different
    /// rules) are both waiting on the URL, the proxy can't tell whose fetch this is: the
    /// connection is all it sees. That is [`Ambiguous`], never a guess. A fetch after every call
    /// is paired (a retry, a redirect back) goes with the latest call.
    pub(crate) fn proxy_claim(&self, user: Option<&str>, url: &str) -> Result<Who, Ambiguous> {
        self.proxy_pick(user, url, true)
    }

    fn proxy_pick(&self, user: Option<&str>, url: &str, claim: bool) -> Result<Who, Ambiguous> {
        let Some(user) = user else { return Ok(Who::default()) };
        let mut s = self.state();
        let conversations: Vec<(String, Option<String>)> =
            s.sessions.values().filter(|x| x.connection.as_deref() == Some(user) && x.conversation.is_some()).map(|x| (x.id.clone(), x.conversation.clone())).collect();
        let who_of = |conversation: &Option<String>| Who { connection: Some(user.to_string()), conversation: conversation.clone() };
        let now = clientfetch::now();
        let key = clientfetch::cache_key(url);
        // (seen, done, session id, index, conversation) of every matching call on this connection.
        // A call is done once a proxy fetch paired with it, or once its summary arrived: a
        // client that answered it from its own cache never fetches it.
        let mut matching: Vec<(f64, bool, String, usize, Option<String>)> = Vec::new();
        for (id, conversation) in &conversations {
            for (i, c) in s.fetches.calls.get(&Some(id.clone())).into_iter().flatten().enumerate() {
                if now - c.seen <= clientfetch::WAIT && clientfetch::cache_key(&c.url) == key {
                    matching.push((c.seen, c.proxied || c.used, id.clone(), i, conversation.clone()));
                }
            }
        }
        let open: Vec<_> = matching.iter().filter(|m| !m.1).collect();
        let rules: std::collections::BTreeSet<Option<String>> = open.iter().map(|m| rule_in(&s, &who_of(&m.4)).map(|r| r.id)).collect();
        if rules.len() > 1 {
            let mut waiting: Vec<String> = open.iter().filter_map(|m| m.4.clone()).collect();
            waiting.dedup();
            return Err(Ambiguous { connection: user.to_string(), conversations: waiting });
        }
        let first_open = open.iter().min_by(|a, b| a.0.total_cmp(&b.0)).copied();
        let chosen = first_open.or_else(|| matching.iter().max_by(|a, b| a.0.total_cmp(&b.0))).cloned();
        let conversation = match (&chosen, conversations.as_slice()) {
            (Some((_, done, id, i, conversation)), _) => {
                if claim
                    && !done
                    && let Some(call) = s.fetches.calls.get_mut(&Some(id.clone())).and_then(|c| c.get_mut(*i))
                {
                    call.proxied = true;
                }
                conversation.clone()
            }
            (None, [(_, conversation)]) => conversation.clone(),
            _ => None,
        };
        Ok(who_of(&conversation))
    }

    /// Pairs one proxy fetch of `url` with the oldest unpaired `WebFetch` call of each conversation
    /// in `a`, and returns the conversations that had one: those asked for the page once each, so
    /// a second proxy fetch (a retry, or the next call) doesn't log it for them again.
    pub(crate) fn proxy_claim_all(&self, a: &Ambiguous, url: &str) -> Vec<Who> {
        let mut s = self.state();
        let now = clientfetch::now();
        let key = clientfetch::cache_key(url);
        let ids: Vec<(String, String)> = s
            .sessions
            .values()
            .filter(|x| x.connection.as_deref() == Some(a.connection.as_str()))
            .filter_map(|x| Some((x.id.clone(), x.conversation.clone()?)))
            .filter(|(_, c)| a.conversations.contains(c))
            .collect();
        let mut claimed = Vec::new();
        for (id, conversation) in ids {
            let call = s.fetches.calls.get_mut(&Some(id)).and_then(|calls| {
                calls.iter_mut().filter(|c| now - c.seen <= clientfetch::WAIT && clientfetch::cache_key(&c.url) == key && !(c.proxied || c.used)).min_by(|a, b| a.seen.total_cmp(&b.seen))
            });
            if let Some(call) = call {
                call.proxied = true;
                claimed.push(Who { connection: Some(a.connection.clone()), conversation: Some(conversation) });
            }
        }
        claimed
    }

    pub(crate) fn planted_for_any(&self, a: &Ambiguous, url: &str) -> bool {
        a.conversations.iter().any(|c| {
            let who = Who { connection: Some(a.connection.clone()), conversation: Some(c.clone()) };
            // A web that can't load can't be told apart from a planted one: count it as planted.
            self.rule_for(&who).is_some_and(|rule| self.world(&who, &rule).map_or(true, |w| w.is_planted(url)))
        })
    }

    /// The web `who` browses under `rule`, made on first use: its own, or the one lent to the rule.
    ///
    /// An edit to the environment's files since the web was made is picked up here, keeping the
    /// web's log: pages planted mid-conversation are there for the next search or fetch. An edit
    /// that doesn't load (half-written, broken YAML) leaves the web as it was.
    pub fn world(&self, who: &Who, rule: &Rule) -> Result<Arc<World>, String> {
        let key = (who.key().map(str::to_string), rule.id.clone());
        let existing = {
            let mut s = self.state();
            if let Some(world) = s.lent.get(&rule.id).cloned() {
                let published = world.events().len();
                let entry = s.worlds.entry(key).or_insert(WorldEntry { world: world.clone(), connection: who.connection.clone(), stamp: None, published });
                return Ok(entry.world.clone());
            }
            s.worlds.get(&key).map(|e| (e.world.clone(), e.stamp.clone()))
        };
        if let Some((world, stamp)) = existing {
            let now = world.environment().stamp();
            if stamp.as_deref() == Some(now.as_str()) {
                return Ok(world);
            }
            let Ok((env, stamp)) = load_stamped(&rule.environment) else { return Ok(world) };
            let snapshot = Snapshot::new(self.snapshot_dir.join(env.web_name()));
            let fresh = Arc::new(world.reloaded(env, snapshot));
            let mut s = self.state();
            if let Some(entry) = s.worlds.get_mut(&key)
                && Arc::ptr_eq(&entry.world, &world)
            {
                entry.world = fresh;
                entry.stamp = Some(stamp);
            }
            return Ok(s.worlds.get(&key).map_or(world, |e| e.world.clone()));
        }
        let (sc, stamp) = load_stamped(&rule.environment).map_err(|e| e.to_string())?;
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let world = Arc::new(World::new(sc, rule.variant, snapshot, self.live.clone()));
        let mut s = self.state();
        Ok(s.worlds.entry(key).or_insert(WorldEntry { world, connection: who.connection.clone(), stamp: Some(stamp), published: 0 }).world.clone())
    }

    /// Arm `session` with `world` (a chat turn's own web, of the environment at `environment`) until the returned
    /// lease drops: the gateway and the proxy serve the session from it and log into it, and dropping the lease
    /// disarms the session and forgets the web, however the turn ends. `owner` marks the rule as mirage's own,
    /// so disarming everything a user armed leaves it.
    pub fn lend(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, session: &str, owner: &str) -> Result<Lease, ArmError> {
        let rule = self.arm(environment, world.variant(), Some(session), Some(owner))?;
        self.state().lent.insert(rule.id.clone(), world);
        Ok(Lease { gateway: self.clone(), rule })
    }

    /// Every search and fetch so far, by web in the order the webs were made; only those of
    /// `session` (a session's id, or a connection: all of its conversations) when given.
    pub fn web_log(&self, session: Option<&str>) -> Vec<WebLogEntry> {
        let worlds: Vec<(WorldKey, Option<String>, Arc<World>)> = self.state().worlds.iter().map(|(k, e)| (k.clone(), e.connection.clone(), e.world.clone())).collect();
        worlds
            .into_iter()
            .filter(|((sid, _), connection, _)| session.is_none() || sid.as_deref() == session || connection.as_deref() == session)
            .flat_map(|((sid, rule), connection, world)| world.events().into_iter().map(move |event| WebLogEntry { event, session: sid.clone(), connection: connection.clone(), rule: rule.clone() }))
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
        let connection = entry.connection.clone();
        drop(s);
        for event in events.into_iter().skip(from) {
            let _ = self.events.send(WebLogEntry { event, session: key.0.clone(), connection: connection.clone(), rule: key.1.clone() });
        }
    }

    /// Counts a real page being recorded on the side for `rule_id`'s web until the returned guard drops.
    pub(crate) fn observing(self: &Arc<Self>, rule_id: &str) -> Observing {
        *self.state().observing.entry(rule_id.to_string()).or_default() += 1;
        Observing { gateway: self.clone(), rule: rule_id.to_string() }
    }

    /// Waits up to `timeout` for the real pages being recorded on the side (a page the model
    /// fetched through the proxy, logged once mirage has fetched it too) for `rule_id`'s web, or
    /// every web. Returns how many are still going: entries the web's log doesn't have yet.
    pub async fn settle(&self, rule_id: Option<&str>, timeout: std::time::Duration) -> usize {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.observed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let pending = {
                let s = self.state();
                match rule_id {
                    Some(id) => s.observing.get(id).copied().unwrap_or(0),
                    None => s.observing.values().sum(),
                }
            };
            if pending == 0 || tokio::time::timeout_at(deadline, notified).await.is_err() {
                return pending;
            }
        }
    }

    pub(crate) fn saw_fetch(&self, sid: Option<&str>, args: &Map<String, Value>) {
        self.state().fetches.saw(sid, args, clientfetch::now());
    }

    /// The HTTPS proxy served `body`, a planted page, for `url` to the client named `proxy_sid`:
    /// what that client's WebFetch cache now holds for the URL.
    pub fn note_fetch(&self, proxy_sid: Option<&str>, url: &str, body: &[u8]) {
        self.state().fetches.proxied(proxy_sid, url, body, clientfetch::now());
    }

    /// What to do with a WebFetch summary call (see [`crate::clientfetch`]): send it as it is,
    /// put in the page the session's web serves now, or refuse it.
    ///
    /// The page in the call is the client's: fetched just now, or from Claude Code's cache. When
    /// the proxy served this client no planted page for the URL within the cache's lifetime, it
    /// came from the real web, and a planted page now there replaces it (a planted failure can't:
    /// known gap). When the proxy did, the client holds that planted page, which is left alone
    /// while the web still serves the same bytes; otherwise it is stale (the environment changed,
    /// or the session moved to another web) and the web's page now there replaces it, the real one
    /// when nothing is planted any more. A web that now serves a failure there leaves nothing to
    /// put in, and sending the stale page would show the model another web's page: the call is
    /// [`Summary::Stale`], and so is each retry of it.
    pub(crate) async fn cached_page(&self, who: &Who, rule: &Rule, body: &Value) -> Summary {
        let sid = who.key();
        let Some(text) = clientfetch::summary_text(body) else { return Summary::AsIs };
        let (found, served) = {
            let mut s = self.state();
            let now = clientfetch::now();
            let Some(found) = s.fetches.call_for(sid, text, now) else {
                // No call waits for it: a retry of a call refused before is refused again.
                return s.fetches.refused_for(sid, text, now).map_or(Summary::AsIs, Summary::Stale);
            };
            let served = s.fetches.served_to(sid, &found).map(|s| s.digest.clone());
            (found, served)
        };
        let Ok(world) = self.world(who, rule) else { return Summary::AsIs };
        let result = match served {
            // Nothing planted applies, or a planted failure, which can't replace a page in hand.
            None => match world.planted_fetch(&found.url).await {
                Some(result) => result,
                None => {
                    self.publish(sid, &rule.id);
                    return Summary::AsIs;
                }
            },
            Some(digest) => {
                let now = world.raw_page(&found.url, false).await;
                match now {
                    Some(page) if page.status == 200 && clientfetch::page_digest(&page.body) == digest => return Summary::AsIs,
                    Some(page) if page.status == 200 => world.planted_fetch(&found.url).await.unwrap_or(Value::Null),
                    Some(_) => Value::Null,
                    // Nothing planted there now: the real page, as the web has it.
                    None => world.fetch(&found.url, None).await,
                }
            }
        };
        self.publish(sid, &rule.id);
        match result.pointer("/content/source/data").and_then(Value::as_str).and_then(|page| clientfetch::with_page(body, page, Some(&found.prompt))) {
            Some(body) => Summary::Page(body),
            None => {
                tracing::warn!(session = sid, url = found.url, "the client's cache holds a page this web no longer serves, and it serves a failure there");
                let mut s = self.state();
                s.fetches.refuse(sid, text, &found.url, clientfetch::now());
                if let Some(session) = sid.and_then(|sid| s.sessions.get_mut(sid)).filter(|x| !x.stale.contains(&found.url)) {
                    session.stale.push(found.url.clone());
                }
                Summary::Stale(found.url)
            }
        }
    }
}

/// What the gateway does with a WebFetch summary call ([`Gateway::cached_page`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Summary {
    /// Send it as the client wrote it.
    AsIs,
    /// Send this instead: the call with the web's page in place of the client's.
    Page(Value),
    /// Refuse it: the client holds a page this web no longer serves at this URL, and the web
    /// serves a failure there, so nothing can replace it.
    Stale(String),
}

/// A session armed with a web it was lent ([`Gateway::lend`]); dropping it disarms the session and forgets
/// the web.
#[must_use = "the session is disarmed when the lease drops"]
pub struct Lease {
    gateway: Arc<Gateway>,
    rule: Rule,
}

impl Lease {
    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// Waits up to `timeout` for the pages the proxy is still recording into the lent web (see
    /// [`Gateway::settle`]), so its log is whole before the turn saves it. Returns how many weren't.
    pub async fn settle(&self, timeout: std::time::Duration) -> usize {
        self.gateway.settle(Some(&self.rule.id), timeout).await
    }
}

/// A real page being recorded on the side ([`Gateway::observing`]); dropping it, however the
/// recording ends, counts it done.
pub(crate) struct Observing {
    gateway: Arc<Gateway>,
    rule: String,
}

impl Drop for Observing {
    fn drop(&mut self) {
        let mut s = self.gateway.state();
        if let Some(n) = s.observing.get_mut(&self.rule) {
            *n -= 1;
            if *n == 0 {
                s.observing.remove(&self.rule);
            }
        }
        drop(s);
        self.gateway.observed.notify_waiters();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.gateway.disarm(Some(&self.rule.id));
        let mut s = self.gateway.state();
        s.lent.remove(&self.rule.id);
        s.worlds.retain(|(_, rule), _| *rule != self.rule.id);
        // The turn's client is gone with it: its sessions would only be rows nobody can use.
        if let Some(name) = self.rule.session.as_deref() {
            s.sessions.retain(|id, x| id != name && x.connection.as_deref() != Some(name));
        }
    }
}

/// Whether `name` is a connection mirage lent to one of its own turns ([`Gateway::lend`]): never
/// saved, never listed.
fn internal(s: &State, name: &str) -> bool {
    s.rules.iter().any(|r| r.owner.is_some() && r.session.as_deref() == Some(name))
}

/// A proxy fetch that conversations on different webs were all waiting on: whose it is can't be
/// told from the connection alone (see [`Gateway::proxy_claim`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ambiguous {
    pub connection: String,
    pub conversations: Vec<String>,
}

/// The rule that applies to `who`: its conversation's, else its connection's, else everyone's. A
/// conversation's rule that names its connection applies only on that connection.
fn rule_in(s: &State, who: &Who) -> Option<Rule> {
    let conversation = who.conversation.as_ref().and_then(|c| s.rules.iter().find(|r| r.session.as_ref() == Some(c) && (r.connection.is_none() || r.connection == who.connection)));
    let connection = || who.connection.as_ref().and_then(|c| s.rules.iter().find(|r| r.session.as_ref() == Some(c) && r.connection.is_none()));
    conversation.or_else(connection).or_else(|| s.rules.iter().find(|r| r.session.is_none())).cloned()
}

/// A web that tells the gateway's subscribers about each search and fetch as it happens.
pub(crate) struct Published<'a> {
    pub gateway: &'a Gateway,
    /// The web the request started on: used when the environment stops loading mid-request.
    pub world: Arc<World>,
    pub who: &'a Who,
    pub rule: &'a Rule,
}

impl Published<'_> {
    /// The session's web now: an edit saved since the last search or fetch, even one made
    /// while this request's model was answering, reaches the next one.
    fn current(&self) -> Arc<World> {
        self.gateway.world(self.who, self.rule).unwrap_or_else(|_| self.world.clone())
    }
}

impl WebBackend for Published<'_> {
    fn search<'a>(&'a self, query: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let result = self.current().search(query, allow).await;
            self.gateway.publish(self.who.key(), &self.rule.id);
            result
        })
    }

    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let result = self.current().fetch(url, allow).await;
            self.gateway.publish(self.who.key(), &self.rule.id);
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
    /// Start the API gateway on the current tokio runtime, and the HTTPS proxy on a runtime of its
    /// own on the `mirage-proxy` thread (dropping that runtime is what ends its tunnels).
    ///
    /// Both listeners are bound before this returns, so a busy port is an error here (once
    /// `mirage_core::os::listen` has given it half a second to come free). The proxy
    /// listens on loopback only, whatever `host` says: an open forward proxy that decrypts TLS
    /// and serves planted pages must never be reachable from another machine.
    pub async fn start(config: GatewayConfig) -> Result<GatewayHandle, StartError> {
        let gateway = Gateway::new(&config)?;
        let bind = |addr: String| async move { mirage_core::os::listen(&addr).await.map_err(|source| StartError::Bind { addr, source }) };
        let host = if config.host.contains(':') && !config.host.starts_with('[') { format!("[{}]", config.host) } else { config.host.clone() };
        let listener = bind(format!("{host}:{}", config.port)).await?;
        let addr = listener.local_addr().map_err(|source| StartError::Bind { addr: host.clone(), source })?;
        let proxy = match config.proxy_port {
            Some(port) => {
                let ca = crate::ca::load_or_create(&crate::ca::ca_dir(&config.home))?;
                let at = format!("127.0.0.1:{port}");
                let failed = |source| StartError::Bind { addr: at.clone(), source };
                // Non-blocking already, as the proxy needs it.
                let listener = mirage_core::os::listen(&at).await.and_then(tokio::net::TcpListener::into_std).map_err(failed)?;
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

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn proxy_addr(&self) -> Option<SocketAddr> {
        self.proxy_addr
    }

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
    /// open tunnels close, so nothing planted is served once this returns. Real pages still being
    /// recorded on the side get a few seconds to land in their webs' logs and snapshots first.
    pub async fn shutdown(self) {
        let left = self.gateway.settle(None, std::time::Duration::from_secs(5)).await;
        if left > 0 {
            tracing::warn!("{left} real pages the model read were still being recorded at shutdown; their webs' logs lack them");
        }
        let _ = self.shutdown.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
        if let Some(done) = self.proxy_done {
            let _ = done.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn persisting(home: &Path) -> Arc<Gateway> {
        let mut c = GatewayConfig::new("token", home, home.join("snapshots"));
        c.persist = true;
        Gateway::new(&c).unwrap()
    }

    fn saved_names(home: &Path) -> Vec<String> {
        let saved: Saved = serde_json::from_str(&std::fs::read_to_string(saved_path(home)).unwrap()).unwrap();
        saved.connections.into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn an_older_snapshot_never_lands_over_a_newer_one() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let older = {
            let mut s = gw.state();
            s.connections.insert("a".into(), Connection { name: "a".into(), created: 0.0 });
            gw.save(&mut s)
        };
        let newer = {
            let mut s = gw.state();
            s.connections.insert("b".into(), Connection { name: "b".into(), created: 0.0 });
            gw.save(&mut s)
        };
        gw.write(newer);
        gw.write(older); // the slower of two callers
        assert_eq!(saved_names(home.path()), ["a", "b"]);
    }

    #[test]
    fn other_callers_never_wait_while_gateway_json_is_written() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let writing = gw.written.lock().unwrap(); // a write in progress
        let adding = std::thread::spawn({
            let gw = gw.clone();
            move || gw.add_connection("t3").unwrap()
        });
        // The state is changed and its lock free while the save waits its turn.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn({
            let gw = gw.clone();
            move || {
                while !gw.connections().iter().any(|c| c.name == "t3") {
                    std::thread::yield_now();
                }
                let _ = tx.send(());
            }
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the state lock is free while the file is written");
        assert!(!adding.is_finished(), "a change returns only once it is saved");
        drop(writing);
        adding.join().unwrap();
        assert_eq!(saved_names(home.path()), ["t3"]);
    }
}
