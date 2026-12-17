//! The gateway's shared state: its routing, each conversation's web, and the web log.
//!
//! One [`Gateway`] backs both servers (the API gateway and the HTTPS proxy), so they share
//! rules, worlds and the log. [`Gateway::start`] runs both and returns a [`GatewayHandle`].
//!
//! Who a request is from, what a rule targets and which rule applies is [`routing`]'s: this file
//! asks it, under the one lock that also guards the webs and the WebFetch calls, so a connection
//! is removed, a request noted and a lent web given back in one step each. Each conversation
//! browses its own web and keeps its own log, so two threads on one connection never see each
//! other's searches.
//!
//! Its parts: [`routing`] (connections, conversations, rules and their targets), [`transcript`]
//! (a conversation as text), [`persist`] (`gateway.json`), [`served`] (`served.json`: the planted
//! pages clients may hold in their WebFetch cache) and [`lifecycle`] (starting the servers and
//! stopping them).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use mirage_core::world::{Allow, WebEvent};
use mirage_core::{HistoryTurn, Live, Snapshot, Variant, World, check_environment, load_environment, load_stamped};
use mirage_model::names::API_URL;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::broadcast;

use crate::clientfetch::{self, FetchLog};
use crate::home::token_path;
use crate::webtools::{MAX_ITERATIONS, WebBackend};
use mirage_core::os::resolve;

mod lifecycle;
mod persist;
mod routing;
mod served;
mod transcript;

pub use lifecycle::GatewayHandle;
pub(crate) use persist::PendingSave;
pub use persist::{GatewayProblem, saved_rules};
use persist::{Written, load_saved};
use routing::Routing;
pub use routing::{Connection, ConnectionRow, Conversation, ConversationRow, Route, RoutingView, Rule, RuleRow, SESSION_HEADER, Target, Tier, Who, who};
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
    pub upstream: String,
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
    /// Connections, conversations and rules: who a request is from and which rule applies to it.
    routing: Routing,
    worlds: IndexMap<WorldKey, WorldEntry>,
    /// Webs lent to a rule ([`Gateway::lend`]): every conversation it applies to browses that one web.
    lent: std::collections::HashMap<String, Arc<World>>,
    fetches: FetchLog,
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

impl Gateway {
    /// A gateway's state without its servers (see [`Gateway::start`]).
    pub fn new(config: &GatewayConfig) -> Result<Arc<Self>, StartError> {
        if config.token.is_empty() {
            return Err(StartError::NoToken);
        }
        let mut state = State { upstream: config.upstream.trim_end_matches('/').to_string(), ..Default::default() };
        let mut persist = config.persist;
        let mut loaded = None;
        if config.persist {
            let (saved, problem) = load_saved(&config.home);
            persist = !matches!(problem, Some(GatewayProblem::NotSaving { .. }));
            loaded = problem;
            state.routing = Routing::restored(saved);
            state.fetches.served.extend(served::load_served(&config.home, clientfetch::now()));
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
        let mut s = self.state();
        let noted = s.routing.note(who, clientfetch::now())?;
        let changed = noted.changed;
        let conversation = noted.conversation;
        if noted.first {
            conversation.client = user_agent.into();
        }
        if conversation.first_prompt.is_empty() {
            // A client's first call may carry no prompt (Claude Code's are all tagged context).
            conversation.first_prompt = first_prompt(body);
        }
        // The latest request is the conversation as it is now, unless it is a side call.
        if let Some(messages) = body.get("messages").and_then(Value::as_array).filter(|_| !side_call(who, body)) {
            conversation.messages = Arc::new(messages.clone());
        }
        if changed { self.save(&mut s) } else { None }
    }

    /// Conversation `id` as readable turns: each message's role and its text, tool calls and tool
    /// results in brief. `None` for a conversation not seen.
    pub fn transcript(&self, id: &str) -> Option<Vec<Turn>> {
        let messages = self.state().routing.conversation(id)?.messages.clone();
        Some(messages.iter().map(|m| turn(m, 2000)).collect())
    }

    /// The Messages API messages of conversation `id`, as its client last sent them, for a reader
    /// in process that draws them itself (the app's transcript). `None` for a conversation not
    /// seen.
    pub fn messages(&self, id: &str) -> Option<Vec<Value>> {
        let messages = self.state().routing.conversation(id)?.messages.clone();
        Some(messages.as_ref().clone())
    }

    /// The same, with every tool result whole: the history an eval promoted from the conversation
    /// replays. A user message holding tool results and the user's own words is two turns, the
    /// results then the words, so the last thing the user asked can be found. `None` for a
    /// conversation not seen; an error for a message that is neither the user's nor the
    /// assistant's.
    pub fn history(&self, id: &str) -> Option<Result<Vec<HistoryTurn>, PromoteError>> {
        let messages = self.state().routing.conversation(id)?.messages.clone();
        Some(messages.iter().flat_map(history_turns).map(history_turn).collect())
    }

    /// Conversation `id` as an eval would start from it: the environment of the rule that applies
    /// to it, and its history split at the last question, both as they are at one moment. A
    /// conversation not seen has nothing attached. `mirage mcp` does the same lookup over the
    /// control API.
    pub fn promotable(&self, id: &str) -> Result<Promotable, PromoteError> {
        let found = {
            let s = self.state();
            s.routing.conversation(id).and_then(|x| Some((s.routing.applies(&x.who())?.0.environment.clone(), x.messages.clone())))
        };
        let (environment, messages) = found.ok_or_else(|| PromoteError::NotAttached(id.to_owned()))?;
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

    /// Save a connection named `name` (see [`crate::clientenv::check_session`]); saving one that
    /// exists changes nothing.
    pub fn add_connection(&self, name: &str) -> Result<Connection, ArmError> {
        crate::clientenv::check_session(name).map_err(|e| ArmError(e.to_string()))?;
        let (c, save) = {
            let mut s = self.state();
            let c = s.routing.add_connection(name, clientfetch::now());
            (c, self.save(&mut s))
        };
        self.write(save);
        Ok(c)
    }

    /// Forget a connection, saved or only seen: its saved entry, the conversations seen on it with
    /// their webs and logs, and the user's rules on it or on those conversations. Returns whether
    /// there was anything. A client still running on it shows up again with its next request.
    pub fn remove_connection(&self, name: &str) -> bool {
        let (found, save) = {
            let mut s = self.state();
            let removed = s.routing.remove_connection(name);
            s.worlds.retain(|_, e| e.connection.as_deref() != Some(name));
            s.fetches.calls.retain(|sid, _| !sid.as_ref().is_some_and(|sid| removed.conversations.contains(sid)));
            (removed.found, self.save(&mut s))
        };
        self.write(save);
        found
    }

    /// Saved connections, then ones only seen in requests or targeted by a rule, each with its
    /// connection rule and its conversations. Connections mirage lent to its own turns aren't
    /// listed.
    pub fn connections(&self) -> Vec<ConnectionRow> {
        self.state().routing.connections()
    }

    /// The default rule, every connection with its conversations, and the conversations on no
    /// connection, each conversation with the rule that applies to it and its tier: one read, so
    /// nothing in it disagrees with anything else in it.
    pub fn routing(&self) -> RoutingView {
        self.state().routing.view()
    }

    /// Arm `target` (a connection's name or a conversation's id; `None`: everyone) with one web
    /// of the environment at `environment`, replacing any rule armed with the same name. `owner`
    /// marks a rule mirage armed for itself.
    pub fn arm(&self, environment: impl AsRef<Path>, variant: Variant, target: Option<&str>, owner: Option<&str>) -> Result<Rule, ArmError> {
        self.arm_with(environment.as_ref(), variant, target, owner, None)
    }

    /// [`arm`](Self::arm), and in the same step the web lent to the rule, if one is: no request
    /// the rule applies to can make a web of its own first.
    fn arm_with(&self, path: &Path, variant: Variant, target: Option<&str>, owner: Option<&str>, lent: Option<Arc<World>>) -> Result<Rule, ArmError> {
        let sc = load_environment(path).map_err(|e| ArmError(e.to_string()))?;
        let problems = check_environment(&sc);
        if !problems.is_empty() {
            return Err(ArmError(format!("{} has problems: {}", path.display(), problems.join("; "))));
        }
        let (rule, save) = {
            let mut s = self.state();
            let rule = s.routing.arm(rule_id(), resolve(path).display().to_string(), variant, target, owner);
            if let Some(world) = lent {
                s.lent.insert(rule.id.clone(), world);
            }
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
        let conversations: Vec<(String, Option<String>)> = s.routing.on_connection(user).filter(|x| x.conversation.is_some()).map(|x| (x.id.clone(), x.conversation.clone())).collect();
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
        let rules: std::collections::BTreeSet<Option<String>> = open.iter().map(|m| s.routing.applies(&who_of(&m.4)).map(|(rule, _)| rule.id.clone())).collect();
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
        let ids: Vec<(String, String)> = s.routing.on_connection(&a.connection).filter_map(|x| Some((x.id.clone(), x.conversation.clone()?))).filter(|(_, c)| a.conversations.contains(c)).collect();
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
                let entry = s.worlds.entry(key).or_insert(WorldEntry { world, connection: who.connection.clone(), stamp: None, published });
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

    /// Arm connection `connection` with `world` (a chat turn's own web, of the environment at `environment`)
    /// until the returned lease drops: the gateway and the proxy serve the connection from it and log into
    /// it, and dropping the lease disarms the connection and forgets the web, however the turn ends. `owner`
    /// marks the rule as mirage's own, so disarming everything a user armed leaves it, and the connection as
    /// lent: never saved, never listed.
    pub fn lend(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, connection: &str, owner: &str) -> Result<Lease, ArmError> {
        let rule = self.arm_with(environment.as_ref(), world.variant(), Some(connection), Some(owner), Some(world))?;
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
    /// what that client's WebFetch cache now holds for the URL. A persisting gateway has it in
    /// `served.json` when this returns, so the proxy calls it before the page goes out and a
    /// restart still knows the client holds it ([`served`]).
    pub fn note_fetch(&self, proxy_sid: Option<&str>, url: &str, body: &[u8]) {
        let save = self.noted_fetch(proxy_sid, url, body);
        self.write_served(save);
    }

    /// [`note_fetch`](Self::note_fetch) without the write: what to write, for a caller on the
    /// runtime to hand to a blocking thread ([`served::PendingServed`]).
    pub(crate) fn noted_fetch(&self, proxy_sid: Option<&str>, url: &str, body: &[u8]) -> Option<served::PendingServed> {
        let now = clientfetch::now();
        let mut s = self.state();
        s.fetches.proxied(proxy_sid, url, body, now);
        self.save_served(&mut s, now)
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
    /// [`Summary::Stale`]. A retry of a summary call answers to the same `WebFetch` call
    /// ([`clientfetch::FetchLog::call_for`]) and is decided again here, on the web as it is now.
    pub(crate) async fn cached_page(&self, who: &Who, rule: &Rule, body: &Value) -> Summary {
        let sid = who.key();
        let Some(text) = clientfetch::summary_text(body) else { return Summary::AsIs };
        let (found, served) = {
            let mut s = self.state();
            let Some(found) = s.fetches.call_for(sid, text, clientfetch::now()) else { return Summary::AsIs };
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
                if let Some(conversation) = sid.and_then(|sid| s.routing.conversation_mut(sid)).filter(|x| !x.stale.contains(&found.url)) {
                    conversation.stale.push(found.url.clone());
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
    /// The rule, its web and the conversations seen on the lent connection go in one step: no
    /// request finds the rule without its web, or the web without its rule.
    fn drop(&mut self) {
        let save = {
            let mut s = self.gateway.state();
            s.routing.release(&self.rule);
            s.lent.remove(&self.rule.id);
            s.worlds.retain(|(_, rule), _| *rule != self.rule.id);
            self.gateway.save(&mut s)
        };
        self.gateway.write(save);
    }
}

/// A proxy fetch that conversations on different webs were all waiting on: whose it is can't be
/// told from the connection alone (see [`Gateway::proxy_claim`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ambiguous {
    pub connection: String,
    pub conversations: Vec<String>,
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
