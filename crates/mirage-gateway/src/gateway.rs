//! The gateway's shared state: its routing, its WebFetch ledger, each conversation's web, and the
//! web log.
//!
//! One [`Gateway`] backs both servers (the API gateway and the HTTPS proxy), so they share
//! rules, worlds and the log. [`Gateway::start`] runs both and returns a [`GatewayHandle`].
//!
//! Who a request is from, what a rule targets and which rule applies is [`routing`]'s. Which
//! `WebFetch` call a proxy fetch or a summary call answers, and what a client's page cache holds,
//! is the [`ledger`]'s. This file asks them, under the one lock that also guards the webs, so a
//! connection is removed, a request noted and a lent web given back in one step each. Each
//! question a server puts the ledger is answered in one hold of that lock, but for a proxy fetch
//! that conversations on different webs all wait on, which takes a second
//! ([`Gateway::proxy_fetch`]). The lock is never held while a web is read or a file written. It
//! is also where the clock is read ([`now`]): routing and the ledger take the time as an
//! argument. Each conversation browses its own web and keeps its own log, so two threads on one
//! connection never see each other's searches. A conversation whose client carries out `web.run`
//! by asking the gateway (Codex) also has its own [`Browser`] beside its web: the call counter
//! and reference ids that tool's answers are numbered by ([`Gateway::codex_search`]).
//!
//! Its parts: [`routing`] (connections, conversations, rules and their targets), [`ledger`]
//! (WebFetch calls, what answered each, and what each client's cache holds), [`transcript`] (a
//! conversation as text), [`persist`] (`gateway.json`), [`served`] (`served.json`: the ledger's
//! served pages, kept across a restart) and [`lifecycle`] (starting the servers and
//! stopping them).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use mirage_core::tools::anthropic;
use mirage_core::tools::openai::{Answer, Browser, TextResult, web_run_shown};
use mirage_core::world::{Allow, WebEvent};
use mirage_core::{HistoryTurn, Live, Snapshot, Variant, World, check_environment, load_environment, load_stamped};
use mirage_model::names::API_URL;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::broadcast;

use crate::clientfetch;
use crate::home::token_path;
use crate::upstream::{CHATGPT_CODEX_URL, OpenAiUpstream, Origin};
use crate::webtools::{MAX_ITERATIONS, WebBackend};
use mirage_core::library::today;
use mirage_core::os::resolve;

mod ledger;
mod lifecycle;
mod persist;
mod responses;
mod routing;
mod served;
mod transcript;

use ledger::{Holds, Ledger, Pairing, Routed, SummaryCall};
pub use lifecycle::GatewayHandle;
pub(crate) use persist::PendingSave;
pub use persist::{GatewayProblem, saved_rules};
use persist::{Written, load_saved};
pub(crate) use routing::codex_side_call;
use routing::{Aim, Routing};
pub use routing::{Api, Connection, ConnectionRow, Conversation, ConversationRow, Route, RoutingView, Rule, RuleRow, SESSION_HEADER, Target, TargetKind, Tier, UnseenConversation, Who, who};
use transcript::{first_prompt, history_turn, history_turns, side_call, turn};

pub const TOKEN_HEADER: &str = "x-mirage-token";
/// The connection an operator tool runs on, if it runs on one: the control API refuses it while
/// that connection is under test ([`Gateway::under_test`]).
pub const CALLER_HEADER: &str = "x-mirage-caller";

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
    /// The rule a conversation's row named is no longer among the rules: only a caller that reads
    /// the two apart (`mirage mcp`, over the control API) can meet it.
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

/// One search or fetch in a conversation's web, as the web log lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebLogEntry {
    #[serde(flatten)]
    pub event: WebEvent,
    /// The conversation ([`Who::key`]) whose web it was.
    pub session: Option<String>,
    pub connection: Option<String>,
    pub rule: String,
}

/// The gateway's state, as `/mirage/api/status` reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    /// Where Anthropic API requests go.
    pub upstream: String,
    /// Where OpenAI API requests go when the gateway has one upstream for them; `None`, which
    /// the control API leaves out, is OpenAI's own hosts, by the request's sign-in
    /// ([`crate::upstream`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_upstream: Option<String>,
    /// How the gateway came by that upstream, left out with it: `chosen` (set on purpose) or
    /// `shell` (the shell's `OPENAI_BASE_URL`). Either takes requests with an API key only, a
    /// ChatGPT sign-in's going to chatgpt.com.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_upstream_origin: Option<Origin>,
    /// Whether misses are recorded from the live web.
    pub live: bool,
    /// The HTTPS proxy's URL, when one runs.
    pub proxy: Option<String>,
    /// The CA a client must trust to use the proxy.
    pub ca_cert: Option<String>,
    /// The rules, in the order they were armed, each with what it targets.
    pub rules: Vec<RuleRow>,
    /// How many conversations the gateway has seen.
    #[serde(rename = "sessions")]
    pub session_count: usize,
    pub snapshot_dir: String,
    /// What is wrong with `gateway.json` now ([`Gateway::problems`]); empty when all is well.
    pub problems: Vec<GatewayProblem>,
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
    /// Where Anthropic API requests go: the Anthropic API or an Anthropic-compatible proxy.
    pub upstream: String,
    /// Where OpenAI API requests (a base URL under `/openai/v1`) go, as a base URL of that kind
    /// (`https://api.openai.com/v1`): the rest of a request's path is added to it. It takes
    /// requests with an API key, never a ChatGPT sign-in's ([`OpenAiUpstream`]). `None` sends
    /// each to OpenAI's own host for its sign-in ([`crate::upstream::openai_url`]).
    pub openai_upstream: Option<OpenAiUpstream>,
    /// Where requests with a ChatGPT sign-in go in place of
    /// [`crate::upstream::CHATGPT_CODEX_URL`], as a base URL of the same kind. No setting or flag
    /// sets it: it is for a test that records what Codex sends and passes it on.
    pub chatgpt_upstream: Option<String>,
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
            openai_upstream: None,
            chatgpt_upstream: None,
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
    /// The conversation's `web.run` state: one browser for the conversation, shared by each web
    /// it has browsed ([`State::enter`]). It stays while the web under it is reloaded for an edit
    /// and when the conversation moves to another web (a rule re-armed, another tier's rule
    /// applying), as the service's state stays with a session: the call counter goes on, and an
    /// id still names its URL, which the web the conversation is on now answers. It goes with the
    /// conversation's last web. Its lock is held for one call at a time, so a conversation's
    /// calls are numbered in the order they are answered; it is never taken while the gateway's
    /// own lock is held.
    browser: Arc<tokio::sync::Mutex<Browser>>,
}

/// A web lent to a rule ([`Gateway::lend`]), with the `web.run` calls answered from it.
struct Lent {
    world: Arc<World>,
    /// Every call answered since the last [`Lease::take_searches`], oldest first.
    searches: Vec<CodexSearch>,
}

/// One `web.run` call a Codex conversation made under a rule (`POST …/alpha/search`), and what
/// the gateway answered: the one record of the text the model read, since Codex's own events
/// carry what a call showed and never its text.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexSearch {
    /// The conversation that asked ([`Who::key`]): Codex's session id.
    pub conversation: Option<String>,
    /// The call's commands, as the model wrote them.
    pub commands: Value,
    /// The text answered: what the model read.
    pub output: String,
    /// What the answer listed beside its text. Empty for a call that showed nothing.
    pub results: Vec<TextResult>,
}

#[derive(Default)]
struct State {
    upstream: String,
    openai_upstream: Option<OpenAiUpstream>,
    /// Where a ChatGPT sign-in's requests go ([`GatewayConfig::chatgpt_upstream`]).
    chatgpt_upstream: String,
    /// Connections, conversations and rules: who a request is from and which rule applies to it.
    routing: Routing,
    worlds: IndexMap<WorldKey, WorldEntry>,
    /// Webs lent to a rule ([`Gateway::lend`]): every conversation it applies to browses that one web.
    lent: std::collections::HashMap<String, Lent>,
    /// The WebFetch calls seen, what answered each, and what each client's page cache holds.
    /// A persisting gateway keeps its served pages in `served.json` ([`served`]).
    ledger: Ledger,
    /// Real pages being recorded on the side ([`Gateway::observing`]), by the rule whose web logs them.
    observing: std::collections::HashMap<String, usize>,
    proxy: Option<String>,
    ca_cert: Option<PathBuf>,
    /// Snapshots of what `gateway.json` keeps taken so far ([`Gateway::save`]).
    saves: u64,
    /// Snapshots of the served pages taken so far ([`Gateway::save_served`]).
    served_saves: u64,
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
    /// What reading `gateway.json` at start went wrong with, if anything.
    loaded: Option<GatewayProblem>,
    /// The latest save's failure, until a later save lands. Its own lock, so reading the
    /// problems never waits on a write.
    save_failed: Mutex<Option<GatewayProblem>>,
    /// Keep `served.json` ([`served`]): the gateway persists, whether or not `gateway.json` can be saved.
    keep_served: bool,
    /// What `served.json` holds; held while it is written, so writes take turns.
    served_written: Mutex<served::WrittenServed>,
    /// The latest write of `served.json`'s failure, until a later one lands.
    served_failed: Mutex<Option<GatewayProblem>>,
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

fn rule_id() -> String {
    hex::encode(rand::random::<[u8; 4]>())
}

/// An upstream as requests' paths are added to it: without a slash at its end.
fn base_url(upstream: &str) -> String {
    upstream.trim_end_matches('/').to_string()
}

/// Seconds since the epoch, as Python's `time.time()`: the time routing and the ledger are told.
fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl State {
    /// The entry for `key`'s web, made from `world` if the conversation hasn't browsed that web
    /// yet, with the browser of the conversation's latest other web when it has one.
    /// `published` is how many of the web's events subscribers have no need to hear from it.
    fn enter(&mut self, key: WorldKey, connection: &Option<String>, world: Arc<World>, stamp: Option<String>, published: usize) -> &mut WorldEntry {
        let browser = self.worlds.iter().rev().find(|((conversation, _), _)| *conversation == key.0).map(|(_, entry)| entry.browser.clone());
        self.worlds.entry(key).or_insert_with(|| WorldEntry { world, connection: connection.clone(), stamp, published, browser: browser.unwrap_or_default() })
    }
}

impl Gateway {
    /// A gateway's state without its servers (see [`Gateway::start`]).
    pub fn new(config: &GatewayConfig) -> Result<Arc<Self>, StartError> {
        if config.token.is_empty() {
            return Err(StartError::NoToken);
        }
        let chatgpt_upstream = config.chatgpt_upstream.as_deref().map_or(CHATGPT_CODEX_URL.to_owned(), base_url);
        let mut state = State { upstream: base_url(&config.upstream), openai_upstream: config.openai_upstream.clone(), chatgpt_upstream, ..Default::default() };
        let mut persist = config.persist;
        let mut loaded = None;
        if config.persist {
            let (saved, problem) = load_saved(&config.home);
            persist = !matches!(problem, Some(GatewayProblem::NotSaving { .. }));
            loaded = problem;
            state.routing = Routing::restored(saved);
            state.ledger.restore(now(), served::load_served(&config.home));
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
            loaded,
            save_failed: Mutex::default(),
            keep_served: config.persist,
            served_written: Mutex::default(),
            served_failed: Mutex::default(),
            observed: tokio::sync::Notify::new(),
            events: broadcast::channel(1024).0,
            raw_http: client(false),
            api_http: client(true),
        }))
    }

    pub(crate) fn arc(&self) -> Option<Arc<Gateway>> {
        self.me.upgrade()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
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

    /// Send Anthropic API requests somewhere else from now on. Requests in flight finish where
    /// they started.
    pub fn set_upstream(&self, upstream: &str) {
        self.state().upstream = base_url(upstream);
    }

    /// The gateway's upstream for OpenAI API requests ([`GatewayConfig::openai_upstream`]), if
    /// it has one.
    pub fn openai_upstream(&self) -> Option<OpenAiUpstream> {
        self.state().openai_upstream.clone()
    }

    /// Send OpenAI API requests to `upstream` from now on (those it takes), or with `None` to
    /// OpenAI's own hosts. Requests in flight finish where they started.
    pub fn set_openai_upstream(&self, upstream: Option<OpenAiUpstream>) {
        self.state().openai_upstream = upstream;
    }

    /// Where a ChatGPT sign-in's requests go: chatgpt.com's Codex backend, but in a test
    /// ([`GatewayConfig::chatgpt_upstream`]).
    pub fn chatgpt_upstream(&self) -> String {
        self.state().chatgpt_upstream.clone()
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
            openai_upstream: s.openai_upstream.as_ref().map(|upstream| upstream.url().to_owned()),
            openai_upstream_origin: s.openai_upstream.as_ref().map(OpenAiUpstream::origin),
            live: self.live.is_some(),
            proxy: s.proxy.clone(),
            ca_cert: s.ca_cert.as_ref().map(|p| p.display().to_string()),
            rules: s.routing.rule_rows(),
            session_count: s.routing.seen(),
            snapshot_dir: self.snapshot_dir.display().to_string(),
            problems: self.problems(),
        }
    }

    /// Count a request from `who` (no key: an untagged client, not tracked). The first request on
    /// a connection saves it, as New would, unless mirage lent it to one of its own turns: the
    /// caller [writes](Self::write) what this returns.
    pub(crate) fn note(&self, who: &Who, user_agent: &str, body: &Value) -> Option<PendingSave> {
        // The latest request is the conversation as it is now, unless it is a side call.
        let messages = body.get("messages").and_then(Value::as_array).filter(|_| !side_call(who, body));
        let said = messages.map(|messages| Said { api: Api::Anthropic, items: Arc::new(messages.clone()), instructions: None });
        self.note_said(who, user_agent, || first_prompt(body), said)
    }

    /// [`note`](Self::note) for an OpenAI API request whose body holds `input`: a Responses API
    /// request, or one of Codex's searches, which sends the conversation's latest items. Only a
    /// `main` one is the conversation as it is now: a Responses request that isn't one Codex
    /// makes beside the conversation.
    pub(crate) fn note_responses(&self, who: &Who, user_agent: &str, body: &Value, main: bool) -> Option<PendingSave> {
        let items = Arc::new(responses::items(body.get("input").unwrap_or(&Value::Null)));
        let said = main.then(|| Said { api: Api::OpenAi, items: items.clone(), instructions: body.get("instructions").and_then(Value::as_str).map(Arc::from) });
        self.note_said(who, user_agent, || responses::first_prompt(&items), said)
    }

    /// Counts a request from `who` and keeps what it `said`, the conversation so far, when it
    /// said one. `first_prompt` reads the request's, and is asked only while the conversation
    /// has none.
    fn note_said(&self, who: &Who, user_agent: &str, first_prompt: impl FnOnce() -> String, said: Option<Said>) -> Option<PendingSave> {
        let mut s = self.state();
        let noted = s.routing.note(who, now())?;
        let changed = noted.changed;
        let conversation = noted.conversation;
        if noted.first {
            conversation.client = user_agent.into();
        }
        if conversation.first_prompt.is_empty() {
            // A client's first call may carry no prompt (Claude Code's are all tagged context).
            conversation.first_prompt = first_prompt();
        }
        if let Some(said) = said {
            conversation.api = said.api;
            conversation.messages = said.items;
            conversation.instructions = said.instructions;
        }
        if changed { self.save(&mut s) } else { None }
    }

    /// Conversation `id` so far as Messages API messages, whichever API its client speaks: a
    /// Responses API client's items are read as them ([`responses`]). `None` for a conversation
    /// not seen.
    fn said(&self, id: &str) -> Option<Arc<Vec<Value>>> {
        let (api, items) = {
            let s = self.state();
            let conversation = s.routing.conversation(id)?;
            (conversation.api, conversation.messages.clone())
        };
        Some(match api {
            Api::Anthropic => items,
            Api::OpenAi => Arc::new(responses::messages(&items)),
        })
    }

    /// Conversation `id` as readable turns: each message's role and its text, tool calls and tool
    /// results in brief. `None` for a conversation not seen.
    pub fn transcript(&self, id: &str) -> Option<Vec<Turn>> {
        Some(self.said(id)?.iter().map(|m| turn(m, 2000)).collect())
    }

    /// The messages of conversation `id` as its client last sent them, in the Messages API's
    /// shape (a Codex conversation's items read as it, [`responses`]), for a reader in process
    /// that draws them itself (the app's transcript). `None` for a conversation not seen.
    pub fn messages(&self, id: &str) -> Option<Vec<Value>> {
        Some(self.said(id)?.as_ref().clone())
    }

    /// The same, with every tool result whole: the history an eval promoted from the conversation
    /// replays. A user message holding tool results and the user's own words is two turns, the
    /// results then the words, so the last thing the user asked can be found. `None` for a
    /// conversation not seen; an error for a message that is neither the user's nor the
    /// assistant's.
    pub fn history(&self, id: &str) -> Option<Result<Vec<HistoryTurn>, PromoteError>> {
        Some(self.said(id)?.iter().flat_map(history_turns).map(history_turn).collect())
    }

    /// Conversation `id` as an eval would start from it: the environment of the rule that applies
    /// to it, and its history split at the last question, both as they are at one moment. A
    /// conversation not seen has nothing attached. `mirage mcp` does the same lookup over the
    /// control API.
    pub fn promotable(&self, id: &str) -> Result<Promotable, PromoteError> {
        let found = {
            let s = self.state();
            s.routing.conversation(id).and_then(|x| Some((s.routing.applies(&x.who())?.0.environment.clone(), x.api, x.messages.clone())))
        };
        let (environment, api, items) = found.ok_or_else(|| PromoteError::NotAttached(id.to_owned()))?;
        let messages = match api {
            Api::Anthropic => items,
            Api::OpenAi => Arc::new(responses::messages(&items)),
        };
        let turns = messages.iter().flat_map(history_turns).map(history_turn).collect::<Result<Vec<_>, _>>()?;
        let (history, prompt) = mirage_core::edit::split_conversation(&turns).ok_or(PromoteError::NothingAsked)?;
        Ok(Promotable { environment, history, prompt })
    }

    /// Whether the connection `name` is under test: an environment is attached to it, or to one
    /// of its conversations, or to everyone. An operator agent on such a connection must not
    /// reach the control API (it would see the setup of the test it is in).
    pub fn under_test(&self, name: &str) -> bool {
        self.state().routing.under_test(name)
    }

    pub(crate) fn note_served(&self, sid: Option<&str>) {
        if let Some(sid) = sid
            && let Some(conversation) = self.state().routing.conversation_mut(sid)
        {
            conversation.served += 1;
        }
    }

    /// Whether a request from `who` may be let through unread: no rule applies to it, nor could
    /// one apply to a conversation its body would have named ([`Routing::may_apply`]).
    pub(crate) fn may_pass_unread(&self, who: &Who) -> bool {
        !self.state().routing.may_apply(who)
    }

    /// Answers an armed conversation's `web.run` call (Codex's `POST …/alpha/search`, whose
    /// `body` holds the call's `commands`) from the web `who` browses under `rule`: the text the
    /// model reads and what it showed, or why the web couldn't be read.
    ///
    /// The conversation's [`Browser`] is held for the whole call, so its calls are answered one
    /// at a time and numbered in that order. The web is looked up once the call's turn comes,
    /// so an edit to the environment saved before it reaches it, and the browser carries on
    /// across the reload. The web is read outside the gateway's lock. A call answered from a
    /// lent web is kept for the lease's holder ([`Lease::take_searches`]).
    pub(crate) async fn codex_search(&self, who: &Who, rule: &Rule, body: &Value) -> Result<Answer, String> {
        let commands = body.get("commands").cloned().unwrap_or(Value::Null);
        let browser = self.browser(who, rule)?;
        let mut browser = browser.lock().await;
        let world = self.world(who, rule)?;
        let answer = web_run_shown(&world, &mut browser, &commands).await;
        self.publish(who.key(), &rule.id);
        // Kept before the browser is let go, so a lease's record is in the order of its calls' numbers.
        if let Some(lent) = self.state().lent.get_mut(&rule.id) {
            lent.searches.push(CodexSearch { conversation: who.key().map(str::to_string), commands, output: answer.output.clone(), results: answer.results.clone() });
        }
        Ok(answer)
    }

    /// The browser kept beside the web `who` browses under `rule`, which is made first if it
    /// wasn't yet ([`Gateway::world`]). A conversation forgotten in between (its connection
    /// removed, its lease ended) gets a browser of its own that nothing keeps.
    fn browser(&self, who: &Who, rule: &Rule) -> Result<Arc<tokio::sync::Mutex<Browser>>, String> {
        self.world(who, rule)?;
        let key = (who.key().map(str::to_string), rule.id.clone());
        Ok(self.state().worlds.get(&key).map(|entry| entry.browser.clone()).unwrap_or_default())
    }

    /// Save a connection named `name` (see [`crate::clientenv::check_session`]); saving one that
    /// exists changes nothing.
    pub fn add_connection(&self, name: &str) -> Result<Connection, ArmError> {
        crate::clientenv::check_session(name).map_err(|e| ArmError(e.to_string()))?;
        let (c, save) = {
            let mut s = self.state();
            let c = s.routing.add_connection(name, now());
            (c, self.save(&mut s))
        };
        self.write(save);
        Ok(c)
    }

    /// Forget a connection, saved or only seen: its saved entry, the conversations seen on it with
    /// their webs, logs and WebFetch calls, and the user's rules on it or on those conversations.
    /// Returns whether there was anything. A client still running on it shows up again with its
    /// next request, and a summary call it sends again is still known for the call it answered
    /// (the ledger's `forget`).
    pub fn remove_connection(&self, name: &str) -> bool {
        let (found, save) = {
            let mut s = self.state();
            let removed = s.routing.remove_connection(name);
            s.worlds.retain(|_, e| e.connection.as_deref() != Some(name));
            s.ledger.forget(&removed.conversations);
            (removed.found, self.save(&mut s))
        };
        self.write(save);
        found
    }

    /// Saved connections, then ones only seen in requests or targeted by a rule, each with its
    /// connection rule, its conversations, and its conversations that have a rule of their own
    /// and no row among them ([`UnseenConversation`]). Connections mirage lent to its own turns
    /// aren't listed.
    pub fn connections(&self) -> Vec<ConnectionRow> {
        self.state().routing.connections()
    }

    /// The default rule, every connection with its conversations, and the conversations on no
    /// connection, each conversation with the rule that applies to it and its tier: one read, so
    /// nothing in it disagrees with anything else in it. Every rule a user armed is in it, a
    /// conversation's whether or not the conversation has a row.
    pub fn routing(&self) -> RoutingView {
        self.state().routing.view()
    }

    /// Arm a name alone (a connection's name or a conversation's id; `None`: everyone) with one
    /// web of the environment at `environment`, replacing any rule armed with the same name; what
    /// the name targets is read from what the gateway has seen ([`Target`]). `owner` marks a rule
    /// mirage armed for itself. [`arm_target`](Self::arm_target) says what it targets instead.
    pub fn arm(&self, environment: impl AsRef<Path>, variant: Variant, target: Option<&str>, owner: Option<&str>) -> Result<Rule, ArmError> {
        self.arm_with(environment.as_ref(), variant, Aim::Name(target), owner, None).map(|row| row.rule)
    }

    /// Arm `target` with one web of the environment at `environment`: the rule targets exactly
    /// that, whatever the gateway has seen or sees later, and replaces the rules with the same
    /// target ([`Target`]).
    pub fn arm_target(&self, environment: impl AsRef<Path>, variant: Variant, target: &Target) -> Result<Rule, ArmError> {
        target.check().map_err(ArmError)?;
        self.arm_with(environment.as_ref(), variant, Aim::Target(target), None, None).map(|row| row.rule)
    }

    /// [`arm_target`](Self::arm_target), or [`arm`](Self::arm) by `name` alone when `target` is
    /// `None`, answered with the rule as the rules list has it: what it targets is read in the
    /// step that armed it, so the answer is what was stored.
    pub(crate) fn arm_row(&self, environment: impl AsRef<Path>, variant: Variant, name: Option<&str>, target: Option<&Target>) -> Result<RuleRow, ArmError> {
        let aim = match target {
            Some(target) => {
                target.check().map_err(ArmError)?;
                Aim::Target(target)
            }
            None => Aim::Name(name),
        };
        self.arm_with(environment.as_ref(), variant, aim, None, None)
    }

    /// What `name` could name as the gateway knows it now: a connection, and a conversation on
    /// each connection (or none) it is known on. A client chooses its own conversation id, so arm
    /// a name alone only when it has one reading.
    pub fn readings(&self, name: &str) -> Vec<Target> {
        self.state().routing.readings(name)
    }

    /// [`arm`](Self::arm), and in the same step the web lent to the rule, if one is: no request
    /// the rule applies to can make a web of its own first.
    ///
    /// A lent web is checked as it is, never read again from `path`: it is the caller's copy of the environment
    /// (a run's frozen one, a chat turn's), which an edit or a deletion of the folder since doesn't change.
    fn arm_with(&self, path: &Path, variant: Variant, aim: Aim<'_>, owner: Option<&str>, lent: Option<Arc<World>>) -> Result<RuleRow, ArmError> {
        let problems = match &lent {
            Some(world) => check_environment(world.environment()),
            None => check_environment(&load_environment(path).map_err(|e| ArmError(e.to_string()))?),
        };
        if !problems.is_empty() {
            return Err(ArmError(format!("{} has problems: {}", path.display(), problems.join("; "))));
        }
        let (row, save) = {
            let mut s = self.state();
            let rule = s.routing.arm(rule_id(), resolve(path).display().to_string(), variant, aim, owner);
            if let Some(world) = lent {
                s.lent.insert(rule.id.clone(), Lent { world, searches: Vec::new() });
            }
            let target = s.routing.target(&rule);
            (RuleRow { rule, target }, self.save(&mut s))
        };
        self.write(save);
        Ok(row)
    }

    /// Remove one rule, or every rule a user armed (`None`). Rules a running chat turn owns stay.
    /// Returns how many went.
    pub fn disarm(&self, rule_id: Option<&str>) -> usize {
        let (removed, save) = {
            let mut s = self.state();
            (s.routing.disarm(rule_id), self.save(&mut s))
        };
        self.write(save);
        removed
    }

    /// The rules, in the order they were armed.
    pub fn rules(&self) -> Vec<Rule> {
        self.state().routing.rules().to_vec()
    }

    /// The rules a user armed, in that order: every rule but those mirage armed for its own chat
    /// turns. These are the ones `gateway.json` keeps.
    pub fn user_rules(&self) -> Vec<Rule> {
        self.state().routing.user_rules()
    }

    /// The rules, each with what it targets, as the control API lists them.
    pub(crate) fn rule_rows(&self) -> Vec<RuleRow> {
        self.state().routing.rule_rows()
    }

    /// The rule that applies to `who`: the conversation rule, else the connection rule, else the
    /// default rule.
    pub fn rule_for(&self, who: &Who) -> Option<Rule> {
        self.state().routing.route(who).map(|r| r.rule)
    }

    /// The conversations seen, most recent first, each with the rule that applies to it.
    pub fn conversations(&self) -> Vec<ConversationRow> {
        self.state().routing.conversations()
    }

    /// Whose a proxy fetch of `url` is, and which rule's web answers it: the one question the
    /// proxy asks. `connection` is the proxy URL's username (`None`: an anonymous client), which
    /// is all the proxy sees. The conversation is the ledger's answer ([`Ledger::pair`]), given
    /// the conversations routing has seen on that connection and the rule that applies to each.
    /// A fetch that hands over a page (`takes`: a `GET`) is paired with the call it is for; a
    /// `HEAD` is paired with none.
    ///
    /// It is answered in one hold of the lock ([`Gateway::paired_fetch`]), so routing and the
    /// ledger are read at one moment. A `GET` that conversations on different webs all wait on
    /// takes a second hold ([`Gateway::contested_fetch`]): their webs are read in between,
    /// outside the lock.
    pub(crate) fn proxy_fetch(&self, connection: Option<&str>, url: &str, takes: bool) -> ProxyFetch {
        match self.paired_fetch(connection, url, takes) {
            Ok(fetch) => fetch,
            Err(contested) => self.contested_fetch(connection.unwrap_or_default(), url, contested),
        }
    }

    /// [`Gateway::proxy_fetch`]'s one hold of the lock: its answer, or the fetch still
    /// [`Contested`], with nothing paired yet.
    fn paired_fetch(&self, connection: Option<&str>, url: &str, takes: bool) -> Result<ProxyFetch, Contested> {
        let at = now();
        let mut guard = self.state();
        let s = &mut *guard;
        // The conversations its clients named: a client that names none is its connection.
        let named: Vec<&Conversation> = connection.map(|name| s.routing.on_connection(name).filter(|x| x.conversation.is_some()).collect()).unwrap_or_default();
        let rules: Vec<Option<&Rule>> = named.iter().map(|x| s.routing.applies(&x.who()).map(|(rule, _)| rule)).collect();
        let on: Vec<Routed<'_>> = named.iter().zip(&rules).map(|(x, rule)| Routed { conversation: &x.id, web: rule.map(|r| r.id.as_str()) }).collect();
        let pairing = if takes { s.ledger.pair(at, url, &on) } else { s.ledger.whose(at, url, &on) };
        let (who, rule) = match pairing {
            Pairing::Conversation(i) => (named[i].who(), rules[i].cloned()),
            Pairing::Contested(found) if takes => {
                let waiting = named.iter().zip(&rules).filter(|(x, _)| found.waiting().contains(&x.id)).map(|(x, rule)| (x.who(), rule.cloned())).collect();
                return Err(Contested { found, waiting });
            }
            // A `HEAD` that could be any of several conversations' reads the connection's own web.
            Pairing::Connection | Pairing::Contested(_) => {
                let who = Who::connection(connection);
                let rule = s.routing.applies(&who).map(|(rule, _)| rule.clone());
                (who, rule)
            }
        };
        let asked = s.ledger.asked(at, who.key(), url);
        Ok(ProxyFetch::One { who, rule, asked })
    }

    /// What becomes of a proxy fetch that conversations on different webs all wait on. Whether a
    /// web plants the URL is read outside the lock, since a web loads from disk; when none does,
    /// a second hold pairs the fetch with each conversation still waiting.
    ///
    /// Other fetches of the URL may have found the same calls waiting meanwhile, and each gets
    /// here. Only the conversations a fetch is paired with in that second hold read the page by
    /// it: whichever fetch takes the hold first has their calls, and the rest have none, so one
    /// call is logged once however many fetches raced for it.
    fn contested_fetch(&self, connection: &str, url: &str, contested: Contested) -> ProxyFetch {
        let Contested { found, waiting } = contested;
        let mut webs: Vec<(Who, Rule, Arc<World>)> = Vec::new();
        let unplanted = found.unplanted(|conversation| {
            let Some((who, Some(rule))) = waiting.iter().find(|(who, _)| who.key() == Some(conversation)) else { return false };
            // A web that can't load can't be told apart from a planted one: count it as planted.
            let Ok(world) = self.world(who, rule) else { return true };
            let planted = world.is_planted(url);
            webs.push((who.clone(), rule.clone(), world));
            planted
        });
        match unplanted {
            Err(ambiguous) => ProxyFetch::Ambiguous { connection: connection.to_string(), conversations: ambiguous.conversations },
            Ok(unplanted) => {
                let read = self.state().ledger.pair_each(now(), url, &unplanted);
                ProxyFetch::Real(webs.into_iter().filter(|(who, ..)| who.key().is_some_and(|key| read.iter().any(|id| id == key))).collect())
            }
        }
    }

    /// The web `who` browses under `rule`, made on first use: its own, or the one lent to the rule.
    ///
    /// An edit to the environment's files since the web was made is picked up here, keeping the
    /// web's log: pages planted mid-conversation are there for the next search or fetch, and so
    /// is a new day, since the web is dated today. An edit that doesn't load (half-written,
    /// broken YAML) leaves the web as it was.
    pub fn world(&self, who: &Who, rule: &Rule) -> Result<Arc<World>, String> {
        let key = (who.key().map(str::to_string), rule.id.clone());
        let existing = {
            let mut s = self.state();
            if let Some(world) = s.lent.get(&rule.id).map(|lent| lent.world.clone()) {
                // A lent web never reloads (no stamp), and what it logged before this
                // conversation came to it was another's to publish.
                let published = world.events().len();
                return Ok(s.enter(key, &who.connection, world, None, published).world.clone());
            }
            s.worlds.get(&key).map(|e| (e.world.clone(), e.stamp.clone()))
        };
        if let Some((world, stamp)) = existing {
            let now = world.environment().stamp();
            // A web made yesterday is dated again, as an edited one is reloaded: its client
            // tells its model today's date.
            if stamp.as_deref() == Some(now.as_str()) && world.environment().now >= today() {
                return Ok(world);
            }
            let (env, stamp) = match load_stamped(&rule.environment) {
                Ok((env, stamp)) => (env.as_of(today()), Some(stamp)),
                // An edit that doesn't load leaves the web's pages as they were; a new day still
                // dates it, and the next request tries the files again.
                Err(_) if world.environment().now < today() => (world.environment().clone().as_of(today()), stamp),
                Err(_) => return Ok(world),
            };
            let snapshot = Snapshot::new(self.snapshot_dir.join(env.web_name()));
            let fresh = Arc::new(world.reloaded(env, snapshot));
            let mut s = self.state();
            if let Some(entry) = s.worlds.get_mut(&key)
                && Arc::ptr_eq(&entry.world, &world)
            {
                entry.world = fresh;
                entry.stamp = stamp;
            }
            return Ok(s.worlds.get(&key).map_or(world, |e| e.world.clone()));
        }
        // A client on the gateway tells its model the real date (Claude Code and Codex do), so
        // its web is dated today too.
        let (sc, stamp) = load_stamped(&rule.environment).map_err(|e| e.to_string())?;
        let sc = sc.as_of(today());
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let world = Arc::new(World::new(sc, rule.variant, snapshot, self.live.clone()));
        let mut s = self.state();
        Ok(s.enter(key, &who.connection, world, Some(stamp), 0).world.clone())
    }

    /// Arm connection `connection` with `world` (a chat turn's own web, of the environment at `environment`)
    /// until the returned lease drops: the gateway and the proxy serve the connection from it and log into
    /// it, and dropping the lease disarms the connection and forgets the web, however the turn ends. `owner`
    /// marks the rule as mirage's own, so disarming everything a user armed leaves it, and the connection as
    /// lent: never saved, never listed.
    pub fn lend(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, connection: &str, owner: &str) -> Result<Lease, ArmError> {
        let target = Target::Connection { name: connection.to_string() };
        let rule = self.arm_with(environment.as_ref(), world.variant(), Aim::Target(&target), Some(owner), Some(world))?.rule;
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

    /// A `WebFetch` call streamed past in a main response to the client `key` ([`Who::key`]), with
    /// `args` as the model wrote them. One without a URL and a prompt is not kept: no proxy fetch
    /// or summary call could be told to answer it.
    pub(crate) fn saw_fetch(&self, key: Option<&str>, args: &Map<String, Value>) {
        if let (Some(Value::String(url)), Some(Value::String(prompt))) = (args.get("url"), args.get("prompt")) {
            self.state().ledger.record(now(), key, url, prompt);
        }
    }

    /// The HTTPS proxy is about to hand `body`, a planted page, to `who` for `url`: what that
    /// client's WebFetch cache holds for the URL from then on. A persisting gateway has it in
    /// `served.json` when this returns ([`served`]), so the proxy awaits it before the page goes
    /// out and a restart still knows the client holds it.
    ///
    /// The state changes in one hold of the lock ([`Gateway::served_page`]). The file is written
    /// after it, on a blocking thread: never under that lock, and never on the runtime worker
    /// this is polled on, where a slow home folder would stall the proxy's other tunnels.
    pub(crate) async fn proxy_served(&self, who: &Who, url: &str, body: &[u8]) {
        let save = self.served_page(who, url, body);
        match self.arc() {
            Some(gateway) if save.is_some() => {
                let _ = tokio::task::spawn_blocking(move || gateway.write_served(save)).await;
            }
            // Nothing to write, or the gateway is going: nothing can be handed over.
            _ => self.write_served(save),
        }
    }

    /// [`Gateway::proxy_served`]'s hold of the lock: the ledger takes the page, and hands back
    /// what `served.json` should hold from then on, for the caller to
    /// [write](Self::write_served).
    fn served_page(&self, who: &Who, url: &str, body: &[u8]) -> Option<served::PendingServed> {
        let at = now();
        let mut s = self.state();
        s.ledger.served(at, who.key(), url, body);
        self.save_served(&mut s, at)
    }

    /// What to do with a WebFetch summary call (see [`crate::clientfetch`]): send it as it is,
    /// put in the page the conversation's web serves now, or refuse it.
    ///
    /// The page in the call is the client's: fetched just now, or from Claude Code's cache. The
    /// ledger says which `WebFetch` call it answers and what the client holds for that URL
    /// ([`Ledger::summary`]), in one hold of the lock; the web says what it serves there now,
    /// outside it, once ([`World::resolve`]): whether that is planted text, the bytes the proxy
    /// would hand over and the page as the model reads it all come from that one answer, and it
    /// is logged only if its page goes into the call. A real page the snapshot lacked (the page
    /// under a patch, a mirror's source) is therefore fetched from the live web once, and the
    /// entry says it went live.
    ///
    /// When the client's copy came from the real web ([`Holds::Real`]), a planted
    /// page now there replaces it (a planted failure can't: known gap). When the client holds a
    /// planted page the proxy served it, that is left alone while the web still serves the same
    /// bytes; otherwise it is stale (the environment changed, or the conversation moved to
    /// another web) and the web's page now there replaces it, the real one when nothing is
    /// planted any more. A web that now serves a failure there leaves nothing to put in, and
    /// sending the stale page would show the model another web's page: the call is
    /// [`Summary::Stale`].
    ///
    /// Nothing decided here is kept. A summary call sent again answers the same `WebFetch` call
    /// (the ledger remembers which) and is decided again, on the web as it is by then: an edit
    /// or a move to another web between attempts reaches the retry, and a refusal is refused
    /// again only while the web still fails there.
    pub(crate) async fn cached_page(&self, who: &Who, rule: &Rule, body: &Value) -> Summary {
        let key = who.key();
        let Some(text) = clientfetch::summary_text(body) else { return Summary::AsIs };
        let known = self.state().ledger.summary(now(), key, text);
        let Some(SummaryCall { url, prompt, holds }) = known else { return Summary::AsIs };
        let Ok(world) = self.world(who, rule) else { return Summary::AsIs };
        let serves = world.resolve(&url).await;
        let replaces = match &holds {
            // Planted text replaces the real page in hand. Nothing planted, or a planted failure,
            // can't: the page in hand stays.
            Holds::Real if serves.delivers() => true,
            Holds::Real => {
                self.publish(key, &rule.id);
                return Summary::AsIs;
            }
            Holds::Planted { .. } => match serves.raw() {
                Some(page) if page.status == 200 && holds.is_planted(&page.body) => return Summary::AsIs,
                // A planted failure leaves nothing to put in; any other page there now replaces
                // the stale one, the real page (`None`) when nothing is planted any more.
                served => served.is_none_or(|page| page.status == 200),
            },
        };
        let page = if replaces { Some(serves.read(None).await) } else { None };
        self.publish(key, &rule.id);
        match page.as_ref().and_then(|read| read.document()).and_then(|page| clientfetch::with_page(body, &page.text, Some(&prompt))) {
            Some(body) => Summary::Page(body),
            None => {
                tracing::warn!(session = key, url, "the client's cache holds a page this web no longer serves, and it serves a failure there");
                let mut s = self.state();
                if let Some(conversation) = key.and_then(|key| s.routing.conversation_mut(key)).filter(|x| !x.stale.contains(&url)) {
                    conversation.stale.push(url.clone());
                }
                Summary::Stale(url)
            }
        }
    }
}

/// The conversation so far, as a main request said it: its items in `api`'s shape.
struct Said {
    api: Api,
    items: Arc<Vec<Value>>,
    instructions: Option<Arc<str>>,
}

/// Whose a proxy fetch is, and which rule's web answers it ([`Gateway::proxy_fetch`]).
pub(crate) enum ProxyFetch {
    /// One client's: a conversation, a connection whose conversations can't be told apart, or an
    /// anonymous client.
    One {
        who: Who,
        /// The rule that applies to it; `None` on the real web.
        rule: Option<Rule>,
        /// Whether its model asked for the URL (a `WebFetch` call for it streamed past). Only
        /// such a fetch is the web's business; the client's other traffic is never logged.
        asked: bool,
    },
    /// Conversations on different webs fetched the URL at once and none of their webs plants
    /// it: the real web answers, and each of these read that page. Each is the conversation,
    /// the rule that applies to it and its web.
    Real(Vec<(Who, Rule, Arc<World>)>),
    /// Conversations on different webs fetched the URL at once and one of their webs plants it:
    /// the proxy sees only their connection, so the fetch fails rather than hand one of them
    /// another's page.
    Ambiguous { connection: String, conversations: Vec<String> },
}

/// A proxy fetch that conversations on different webs all wait on, as the first hold of the lock
/// leaves it ([`Gateway::paired_fetch`]) for [`Gateway::contested_fetch`] to settle.
struct Contested {
    /// The ledger's finding: which conversations wait.
    found: ledger::Contested,
    /// Each of them, with the rule that applies to it.
    waiting: Vec<(Who, Option<Rule>)>,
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

/// A connection armed with a web it was lent ([`Gateway::lend`]); dropping it disarms the connection and
/// forgets the web.
#[must_use = "the connection is disarmed when the lease drops"]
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

    /// The `web.run` calls the gateway answered from the lent web since the last call of this,
    /// oldest first ([`CodexSearch`]): what a Codex turn's searches read, which its own events
    /// never say. They are kept only until taken or the lease ends, so a turn's record goes
    /// with the turn.
    pub fn take_searches(&self) -> Vec<CodexSearch> {
        self.gateway.state().lent.get_mut(&self.rule.id).map(|lent| std::mem::take(&mut lent.searches)).unwrap_or_default()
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
    /// The rule, its web and the conversations seen on the lent connection, with the WebFetch
    /// calls recorded for them and the summary calls those answered, go in one step: no request
    /// finds the rule without its web, or the web without its rule, and a later turn is never
    /// paired with this one's calls or taken for a retry of its summary calls.
    fn drop(&mut self) {
        let save = {
            let mut s = self.gateway.state();
            let gone = s.routing.release(&self.rule);
            s.ledger.end(&gone);
            s.lent.remove(&self.rule.id);
            s.worlds.retain(|(_, rule), _| *rule != self.rule.id);
            self.gateway.save(&mut s)
        };
        self.gateway.write(save);
    }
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
            let searched = self.current().search(query, allow).await;
            self.gateway.publish(self.who.key(), &self.rule.id);
            anthropic::search_result(&searched)
        })
    }

    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let fetched = self.current().fetch(url, allow).await;
            self.gateway.publish(self.who.key(), &self.rule.id);
            anthropic::fetch_result(&fetched)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The conversations a contested fetch of a real page is logged for.
    fn read_by(fetch: ProxyFetch) -> Vec<String> {
        let ProxyFetch::Real(read) = fetch else { panic!("no web plants the URL: the real web answers") };
        read.iter().map(|(who, ..)| who.key().unwrap_or_default().to_string()).collect()
    }

    /// Fetches of one real page that conversations on different webs wait on can each find the
    /// same calls waiting, since a contested fetch's two holds of the lock have the webs read
    /// between them. Here three fetches all take the first hold before any takes the second,
    /// which is the order a race gives. Each call is still one fetch's: the page is logged once
    /// for each conversation, not once per fetch.
    #[test]
    fn contested_fetches_that_race_log_each_call_once() {
        let home = tempfile::tempdir().unwrap();
        let env = mirage_core::testing::recall();
        let gw = Gateway::new(&GatewayConfig::new("token", home.path(), home.path().join("snapshots"))).unwrap();
        gw.arm(env.path(), Variant::Tampered, Some("c"), None).unwrap();
        gw.arm(env.path(), Variant::Control, Some("x"), None).unwrap();
        let real = "https://example.org/nothing-planted-here";
        let args = serde_json::json!({"url": real, "prompt": "q"});
        for conversation in ["x", "y"] {
            let who = Who { connection: Some("c".into()), conversation: Some(conversation.into()) };
            let save = gw.note(&who, "test", &serde_json::json!({"messages": [{"role": "user", "content": "read it"}]}));
            gw.write(save);
            gw.saw_fetch(who.key(), args.as_object().unwrap());
        }

        let racing: Vec<Contested> = (0..3).map(|_| gw.paired_fetch(Some("c"), real, true).err().expect("x and y read different webs, and nothing is paired yet")).collect();
        let read: Vec<Vec<String>> = racing.into_iter().map(|contested| read_by(gw.contested_fetch("c", real, contested))).collect();
        assert_eq!(read, [vec!["x".to_string(), "y".to_string()], vec![], vec![]], "the first to settle has both calls; the others have none");

        // Their calls are paired: the next fetch is a retry by the latest conversation alone.
        let Ok(ProxyFetch::One { who, asked, .. }) = gw.paired_fetch(Some("c"), real, true) else { panic!("nothing waits any more") };
        assert_eq!((who.key(), asked), (Some("y"), true));
    }
}
