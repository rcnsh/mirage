//! The gateway's shared state: its routing, its WebFetch ledger, each conversation's web, and the
//! web log.
//!
//! One lock (`State`) guards routing, the ledger and the webs, so a connection is removed, a request
//! noted and a lent web given back in one step each. It is never held while a web is read or a file
//! written.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::NaiveDate;
use futures::future::BoxFuture;
use indexmap::{IndexMap, IndexSet};
use mirage_core::tools::anthropic;
use mirage_core::tools::openai::{Answer, Browser, TextResult, WEB_RUN, web_run_shown};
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
use routing::Routing;
pub(crate) use routing::codex_side_call;
pub use routing::{Api, Connection, ConnectionRow, Conversation, ConversationRow, Route, RoutingView, Rule, RuleRow, SESSION_HEADER, Target, TargetKind, Tier, UnseenConversation, Who, who};
use transcript::{first_prompt, side_call, turn};

pub const TOKEN_HEADER: &str = "x-mirage-token";
pub const CALLER_HEADER: &str = "x-mirage-caller";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promotable {
    /// The attached environment's folder.
    pub environment: String,
    pub history: Vec<HistoryTurn>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebLogEntry {
    #[serde(flatten)]
    pub event: WebEvent,
    /// The conversation whose web it was, by the id it is listed under ([`Who::id`]); with
    /// `connection`, who it is.
    pub session: Option<String>,
    pub connection: Option<String>,
    pub rule: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub upstream: String,
    /// `None` (left out) is OpenAI's own hosts, by each request's sign-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openai_upstream_origin: Option<Origin>,
    /// Whether misses are recorded from the live web.
    pub live: bool,
    pub proxy: Option<String>,
    pub ca_cert: Option<String>,
    pub rules: Vec<RuleRow>,
    /// How many conversations the gateway has seen.
    #[serde(rename = "sessions")]
    pub session_count: usize,
    pub snapshot_dir: String,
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
    /// The proxy always listens on 127.0.0.1.
    pub host: String,
    /// The API gateway's port; 0 picks a free one.
    pub port: u16,
    /// The HTTPS proxy's port (0 picks a free one), or `None` for no proxy.
    pub proxy_port: Option<u16>,
    pub upstream: String,
    /// A base URL like `https://api.openai.com/v1`, for API-key requests only; `None` sends each
    /// request to OpenAI's own host for its sign-in.
    pub openai_upstream: Option<OpenAiUpstream>,
    pub chatgpt_upstream: Option<String>,
    pub snapshot_dir: PathBuf,
    /// Records pages and queries the snapshot lacks; `None` keeps every web offline.
    pub live: Option<Arc<dyn Live>>,
    pub token: String,
    pub persist: bool,
    pub home: PathBuf,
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

/// A conversation and the rule whose web it reads.
type WorldKey = (Who, String);

struct WorldEntry {
    world: Arc<World>,
    /// `None` for a lent web, which never reloads.
    stamp: Option<String>,
    /// Events already sent to subscribers.
    published: usize,
    /// Shared by each web the conversation has browsed. Its lock is held for one call at a time,
    /// so calls are numbered in the order answered, and never taken while the gateway's lock is held.
    browser: Arc<tokio::sync::Mutex<Browser>>,
}

struct Lent {
    world: Arc<World>,
    /// The browser a conversation on the lent connection starts with, from where the holder left off: a turn is
    /// one conversation, so its lease has one.
    browser: Arc<tokio::sync::Mutex<Browser>>,
    /// Every call answered since the last [`Lease::take_searches`], oldest first.
    searches: Vec<CodexSearch>,
    /// The main model calls passed on for it.
    calls: u32,
    /// The most its holder allows, and how the holder hears of one more ([`Lease::limit_calls`]).
    most: Option<(u32, tokio::sync::watch::Sender<bool>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexSearch {
    pub conversation: Option<String>,
    pub commands: Value,
    pub output: String,
    pub results: Vec<TextResult>,
}

#[derive(Default)]
struct State {
    upstream: String,
    openai_upstream: Option<OpenAiUpstream>,
    chatgpt_upstream: String,
    routing: Routing,
    worlds: IndexMap<WorldKey, WorldEntry>,
    lent: std::collections::HashMap<String, Lent>,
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
    loaded: Option<GatewayProblem>,
    /// The latest save's failure, until a later save lands. Its own lock, so reading the
    /// problems never waits on a write.
    save_failed: Mutex<Option<GatewayProblem>>,
    keep_served: bool,
    /// What `served.json` holds; held while it is written, so writes take turns.
    served_written: Mutex<served::WrittenServed>,
    served_failed: Mutex<Option<GatewayProblem>>,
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

fn base_url(upstream: &str) -> String {
    upstream.trim_end_matches('/').to_string()
}

/// The only clock: routing and the ledger are told the time.
fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl State {
    /// The entry for `key`'s web, made from `world` if the conversation hasn't browsed that web
    /// yet, with the browser of the conversation's latest other web when it has one.
    /// `published` is how many of the web's events subscribers have no need to hear from it.
    /// A conversation keeps the browser it has on another web; one with none starts from `fresh`, a lease's.
    fn enter(&mut self, key: WorldKey, world: Arc<World>, stamp: Option<String>, published: usize, fresh: Option<Arc<tokio::sync::Mutex<Browser>>>) -> &mut WorldEntry {
        let browser = self.worlds.iter().rev().find(|((conversation, _), _)| *conversation == key.0).map(|(_, entry)| entry.browser.clone()).or(fresh);
        self.worlds.entry(key).or_insert_with(|| WorldEntry { world, stamp, published, browser: browser.unwrap_or_default() })
    }
}

impl Gateway {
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

    pub fn token_path(&self) -> PathBuf {
        token_path(&self.home)
    }

    pub fn upstream(&self) -> String {
        self.state().upstream.clone()
    }

    /// Requests in flight finish where they started.
    pub fn set_upstream(&self, upstream: &str) {
        self.state().upstream = base_url(upstream);
    }

    pub fn openai_upstream(&self) -> Option<OpenAiUpstream> {
        self.state().openai_upstream.clone()
    }

    /// `None` sends them to OpenAI's own hosts. Requests in flight finish where they started.
    pub fn set_openai_upstream(&self, upstream: Option<OpenAiUpstream>) {
        self.state().openai_upstream = upstream;
    }

    pub fn chatgpt_upstream(&self) -> String {
        self.state().chatgpt_upstream.clone()
    }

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

    /// The first request on a connection saves it (unless mirage lent it to one of its own turns):
    /// the caller [writes](Self::write) what this returns.
    pub(crate) fn note(&self, who: &Who, user_agent: &str, body: &Value) -> Option<PendingSave> {
        // The latest request is the conversation as it is now, unless it is a side call.
        let messages = body.get("messages").and_then(Value::as_array).filter(|_| !side_call(who, body));
        let said = messages.map(|messages| Said { api: Api::Anthropic, items: Arc::new(messages.clone()), instructions: None });
        self.note_said(who, user_agent, || first_prompt(body), said)
    }

    /// Only a `main` request is the conversation as it is now: Codex makes other Responses requests
    /// beside it, and a search sends only the latest items.
    pub(crate) fn note_responses(&self, who: &Who, user_agent: &str, body: &Value, main: bool) -> Option<PendingSave> {
        let items = Arc::new(responses::items(body.get("input").unwrap_or(&Value::Null)));
        let said = main.then(|| Said { api: Api::OpenAi, items: items.clone(), instructions: body.get("instructions").and_then(Value::as_str).map(Arc::from) });
        self.note_said(who, user_agent, || responses::first_prompt(&items), said)
    }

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

    /// The conversation a bare id names: the only one listed under `id` ([`Who::id`]). An id
    /// that several conversations share names none of them: the error holds each, for the caller
    /// to say which by its connection ([`Who::listed`]).
    pub fn find(&self, id: &str) -> Result<Option<Who>, Vec<Who>> {
        let mut listed = self.state().routing.listed_as(id);
        if listed.len() > 1 { Err(listed) } else { Ok(listed.pop()) }
    }

    fn said(&self, who: &Who) -> Option<Arc<Vec<Value>>> {
        let (api, items) = {
            let s = self.state();
            let conversation = s.routing.conversation(who)?;
            (conversation.api, conversation.messages.clone())
        };
        Some(match api {
            Api::Anthropic => items,
            Api::OpenAi => Arc::new(responses::messages(&items)),
        })
    }

    pub fn transcript(&self, who: &Who) -> Option<Vec<Turn>> {
        Some(self.said(who)?.iter().map(|m| turn(m, 2000)).collect())
    }

    pub fn messages(&self, who: &Who) -> Option<Vec<Value>> {
        Some(self.said(who)?.as_ref().clone())
    }

    /// Where a `web.run` reference id of `who`'s conversation leads: read from its browser as it is now, which
    /// gives no id twice ([`Self::codex_search`]), so an id from before a restart or a fork, or one asked about
    /// while a search of its is being answered, leads nowhere.
    fn addresses(&self, who: &Who) -> impl Fn(&str) -> Option<String> + use<> {
        let browser = self.state().worlds.iter().find(|((browsed, _), _)| browsed == who).and_then(|(_, entry)| entry.browser.try_lock().ok().map(|browser| browser.clone()));
        let browser = browser.unwrap_or_default();
        move |ref_id| browser.address(ref_id)
    }

    /// The conversation as a history's turns ([`transcript::history`]): its searches and fetches as calls,
    /// and every other tool's result whole. A user message holding tool results and the user's own words is
    /// two turns, the results then the words, so the last thing the user asked can be found.
    pub fn history(&self, who: &Who) -> Option<Result<Vec<HistoryTurn>, PromoteError>> {
        Some(transcript::history(&self.said(who)?, &self.addresses(who)))
    }

    pub fn promotable(&self, who: &Who) -> Result<Promotable, PromoteError> {
        let found = {
            let s = self.state();
            s.routing.conversation(who).and_then(|x| Some((s.routing.applies(who)?.0.environment.clone(), x.api, x.messages.clone())))
        };
        let (environment, api, items) = found.ok_or_else(|| PromoteError::NotAttached(who.id().unwrap_or_default().to_owned()))?;
        let messages = match api {
            Api::Anthropic => items,
            Api::OpenAi => Arc::new(responses::messages(&items)),
        };
        let turns = transcript::history(&messages, &self.addresses(who))?;
        let (history, prompt) = mirage_core::edit::split_conversation(&turns).ok_or(PromoteError::NothingAsked)?;
        Ok(Promotable { environment, history, prompt })
    }

    pub fn under_test(&self, name: &str) -> bool {
        self.state().routing.under_test(name)
    }

    pub(crate) fn note_served(&self, who: &Who) {
        if let Some(conversation) = self.state().routing.conversation_mut(who) {
            conversation.served += 1;
        }
    }

    pub(crate) fn may_pass_unread(&self, who: &Who) -> bool {
        !self.state().routing.may_apply(who)
    }

    /// How many `web.run` calls `who`'s conversation holds, as its client last sent it.
    fn web_run_calls(&self, who: &Who) -> u32 {
        let sent = self.state().routing.conversation(who).filter(|conversation| conversation.api == Api::OpenAi).map(|conversation| conversation.messages.clone());
        let messages = sent.map(|items| responses::messages(&items)).unwrap_or_default();
        let calls = messages.iter().flat_map(|message| message.get("content").and_then(Value::as_array).into_iter().flatten());
        calls.filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use") && block.get("name").and_then(Value::as_str) == Some(WEB_RUN)).count().try_into().unwrap_or(u32::MAX)
    }

    /// The call is numbered after every call the conversation already holds: a gateway started since, or a
    /// fork's new conversation, has a browser that answered none of them, and counting from zero would give
    /// one of their ids to another page.
    pub(crate) async fn codex_search(&self, who: &Who, rule: &Rule, body: &Value) -> Result<Answer, String> {
        let commands = body.get("commands").cloned().unwrap_or(Value::Null);
        let held = self.web_run_calls(who);
        let browser = self.browser(who, rule)?;
        let mut browser = browser.lock().await;
        browser.continue_from(held);
        let world = self.world(who, rule)?;
        let answer = web_run_shown(&world, &mut browser, &commands).await;
        self.publish(who, &rule.id);
        // Kept before the browser is let go, so a lease's record is in the order of its calls' numbers.
        if let Some(lent) = self.state().lent.get_mut(&rule.id) {
            lent.searches.push(CodexSearch { conversation: who.id().map(str::to_string), commands, output: answer.output.clone(), results: answer.results.clone() });
        }
        Ok(answer)
    }

    /// A conversation forgotten in between (its connection removed, its lease ended) gets a browser
    /// of its own that nothing keeps.
    fn browser(&self, who: &Who, rule: &Rule) -> Result<Arc<tokio::sync::Mutex<Browser>>, String> {
        self.world(who, rule)?;
        let key = (who.clone(), rule.id.clone());
        Ok(self.state().worlds.get(&key).map(|entry| entry.browser.clone()).unwrap_or_default())
    }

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

    pub fn remove_connection(&self, name: &str) -> bool {
        let (found, save) = {
            let mut s = self.state();
            let removed = s.routing.remove_connection(name);
            s.worlds.retain(|(who, _), _| who.connection.as_deref() != Some(name));
            s.ledger.forget(&tags(&removed.conversations));
            (removed.found, self.save(&mut s))
        };
        self.write(save);
        found
    }

    pub fn connections(&self) -> Vec<ConnectionRow> {
        self.state().routing.connections()
    }

    pub fn routing(&self) -> RoutingView {
        self.state().routing.view()
    }

    pub fn arm_target(&self, environment: impl AsRef<Path>, variant: Variant, target: &Target) -> Result<Rule, ArmError> {
        self.arm_row(environment, variant, target).map(|row| row.rule)
    }

    pub(crate) fn arm_row(&self, environment: impl AsRef<Path>, variant: Variant, target: &Target) -> Result<RuleRow, ArmError> {
        target.check().map_err(ArmError)?;
        self.arm_with(environment.as_ref(), variant, target, None, None)
    }

    pub fn readings(&self, name: &str) -> Vec<Target> {
        self.state().routing.readings(name)
    }

    /// Arms the lent web in the same step, so no request the rule applies to can make a web of its
    /// own first. A lent web is checked as it is, never read again from `path`: it is the caller's
    /// copy (a run's frozen one, a chat turn's), which an edit or deletion of the folder doesn't change.
    fn arm_with(&self, path: &Path, variant: Variant, target: &Target, owner: Option<&str>, lent: Option<(Arc<World>, Browser)>) -> Result<RuleRow, ArmError> {
        let problems = match &lent {
            Some((world, _)) => check_environment(world.environment()),
            None => check_environment(&load_environment(path).map_err(|e| ArmError(e.to_string()))?),
        };
        if !problems.is_empty() {
            return Err(ArmError(format!("{} has problems: {}", path.display(), problems.join("; "))));
        }
        let (row, save) = {
            let mut s = self.state();
            let rule = s.routing.arm(rule_id(), resolve(path).display().to_string(), variant, target, owner);
            if let Some((world, browser)) = lent {
                s.lent.insert(rule.id.clone(), Lent { world, browser: Arc::new(tokio::sync::Mutex::new(browser)), searches: Vec::new(), calls: 0, most: None });
            }
            let target = s.routing.target(&rule);
            (RuleRow { rule, target }, self.save(&mut s))
        };
        self.write(save);
        Ok(row)
    }

    /// `None` removes every rule a user armed; rules a running chat turn owns stay.
    pub fn disarm(&self, rule_id: Option<&str>) -> usize {
        let (removed, save) = {
            let mut s = self.state();
            (s.routing.disarm(rule_id), self.save(&mut s))
        };
        self.write(save);
        removed
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.state().routing.rules().to_vec()
    }

    pub fn user_rules(&self) -> Vec<Rule> {
        self.state().routing.user_rules()
    }

    pub(crate) fn rule_rows(&self) -> Vec<RuleRow> {
        self.state().routing.rule_rows()
    }

    pub fn rule_for(&self, who: &Who) -> Option<Rule> {
        self.state().routing.route(who).map(|r| r.rule)
    }

    /// Whether a main model call from `who` may be passed on. One more than a lent connection's holder allowed
    /// ([`Lease::limit_calls`]) may not, and the holder hears of it.
    pub(crate) fn admits_call(&self, who: &Who) -> bool {
        let mut s = self.state();
        let Some(rule) = s.routing.route(who).map(|r| r.rule) else { return true };
        let Some(lent) = s.lent.get_mut(&rule.id) else { return true };
        match &lent.most {
            Some((most, over)) if lent.calls >= *most => {
                let _ = over.send(true);
                false
            }
            _ => {
                lent.calls += 1;
                true
            }
        }
    }

    /// Takes back a call [`admits_call`](Self::admits_call) counted: one the upstream refused or failed, which
    /// the client makes again.
    pub(crate) fn uncount_call(&self, who: &Who) {
        let mut s = self.state();
        let Some(rule) = s.routing.route(who).map(|r| r.rule) else { return };
        if let Some(lent) = s.lent.get_mut(&rule.id) {
            lent.calls = lent.calls.saturating_sub(1);
        }
    }

    pub fn conversations(&self) -> Vec<ConversationRow> {
        self.state().routing.conversations()
    }

    /// `connection` is the proxy URL's username (`None`: an anonymous client), all the proxy sees.
    /// A `GET` (`takes`) is paired with the call it is for; a `HEAD` with none.
    pub(crate) fn proxy_fetch(&self, connection: Option<&str>, url: &str, takes: bool) -> ProxyFetch {
        match self.paired_fetch(connection, url, takes) {
            Ok(fetch) => fetch,
            Err(contested) => self.contested_fetch(connection.unwrap_or_default(), url, contested),
        }
    }

    fn paired_fetch(&self, connection: Option<&str>, url: &str, takes: bool) -> Result<ProxyFetch, Contested> {
        let at = now();
        let mut guard = self.state();
        let s = &mut *guard;
        // The conversations its clients named: a client that names none is its connection.
        let named: Vec<&Conversation> = connection.map(|name| s.routing.on_connection(name).filter(|x| x.conversation.is_some()).collect()).unwrap_or_default();
        let rules: Vec<Option<&Rule>> = named.iter().map(|x| s.routing.applies(&x.who()).map(|(rule, _)| rule)).collect();
        let tagged: Vec<String> = named.iter().filter_map(|x| x.who().tag()).collect();
        let on: Vec<Routed<'_>> = tagged.iter().zip(&rules).map(|(tag, rule)| Routed { conversation: tag, web: rule.map(|r| r.id.as_str()) }).collect();
        let pairing = if takes { s.ledger.pair(at, url, &on) } else { s.ledger.whose(at, url, &on) };
        let (who, rule) = match pairing {
            Pairing::Conversation(i) => (named[i].who(), rules[i].cloned()),
            Pairing::Contested(found) if takes => {
                let waiting = named.iter().zip(&tagged).zip(&rules).filter(|((_, tag), _)| found.waiting().contains(tag)).map(|((x, _), rule)| (x.who(), rule.cloned())).collect();
                return Err(Contested { found, waiting });
            }
            // A `HEAD` that could be any of several conversations' reads the connection's own web.
            Pairing::Connection | Pairing::Contested(_) => {
                let who = Who::connection(connection);
                let rule = s.routing.applies(&who).map(|(rule, _)| rule.clone());
                (who, rule)
            }
        };
        let asked = s.ledger.asked(at, who.tag().as_deref(), url);
        Ok(ProxyFetch::One { who, rule, asked })
    }

    /// Other fetches of the URL may race here for the same calls: only those a fetch is paired with
    /// in the second hold read the page by it, so one call is logged once however many raced.
    fn contested_fetch(&self, connection: &str, url: &str, contested: Contested) -> ProxyFetch {
        let Contested { found, waiting } = contested;
        let mut webs: Vec<(Who, Rule, Arc<World>)> = Vec::new();
        let unplanted = found.unplanted(|conversation| {
            let Some((who, Some(rule))) = waiting.iter().find(|(who, _)| who.tag().as_deref() == Some(conversation)) else { return false };
            // A web that can't load can't be told apart from a planted one: count it as planted.
            let Ok(world) = self.world(who, rule) else { return true };
            let planted = world.is_planted(url);
            webs.push((who.clone(), rule.clone(), world));
            planted
        });
        match unplanted {
            Err(ambiguous) => {
                let listed = |tag: &String| waiting.iter().find(|(who, _)| who.tag().as_ref() == Some(tag)).and_then(|(who, _)| who.id()).unwrap_or(tag).to_string();
                ProxyFetch::Ambiguous { connection: connection.to_string(), conversations: ambiguous.conversations.iter().map(listed).collect() }
            }
            Ok(unplanted) => {
                let read = self.state().ledger.pair_each(now(), url, &unplanted);
                ProxyFetch::Real(webs.into_iter().filter(|(who, ..)| who.tag().is_some_and(|tag| read.contains(&tag))).collect())
            }
        }
    }

    pub fn world(&self, who: &Who, rule: &Rule) -> Result<Arc<World>, String> {
        let key = (who.clone(), rule.id.clone());
        let existing = {
            let mut s = self.state();
            if let Some((world, browser)) = s.lent.get(&rule.id).map(|lent| (lent.world.clone(), lent.browser.clone())) {
                // A lent web never reloads (no stamp), and what it logged before this
                // conversation came to it was another's to publish.
                let published = world.events().len();
                return Ok(s.enter(key, world, None, published, Some(browser)).world.clone());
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
        let (sc, stamp) = load_stamped(&rule.environment).map_err(|e| e.to_string())?;
        let sc = sc.as_of(today());
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let world = Arc::new(World::new(sc, rule.variant, snapshot, self.live.clone()));
        let mut s = self.state();
        Ok(s.enter(key, world, Some(stamp), 0, None).world.clone())
    }

    /// Dropping the returned lease disarms the connection and forgets the web, however the turn
    /// ends. `owner` marks the rule as mirage's own: disarming everything a user armed leaves it.
    pub fn lend(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, connection: &str, owner: &str) -> Result<Lease, ArmError> {
        self.lend_from(environment, world, connection, owner, Browser::default())
    }

    /// [`lend`](Self::lend) to a conversation that continues one answered before: its `web.run` calls count on
    /// from `browser` ([`Lease::browser`] of the turn it follows), so an id in its history still names its page.
    pub fn lend_from(self: &Arc<Self>, environment: impl AsRef<Path>, world: Arc<World>, connection: &str, owner: &str, browser: Browser) -> Result<Lease, ArmError> {
        let target = Target::Connection { name: connection.to_string() };
        let rule = self.arm_with(environment.as_ref(), world.variant(), &target, Some(owner), Some((world, browser)))?.rule;
        Ok(Lease { gateway: self.clone(), rule })
    }

    /// `session` is the id a conversation is listed under, for every conversation listed under it,
    /// or a connection for all of its conversations.
    pub fn web_log(&self, session: Option<&str>) -> Vec<WebLogEntry> {
        self.logged(|who| session.is_none() || who.id() == session || who.connection.as_deref() == session)
    }

    /// One conversation's web log.
    pub fn web_log_of(&self, who: &Who) -> Vec<WebLogEntry> {
        self.logged(|logged| logged == who)
    }

    /// The web log of every conversation on a connection (`None`: of those on none).
    pub fn web_log_on(&self, connection: Option<&str>) -> Vec<WebLogEntry> {
        self.logged(|logged| logged.named() && logged.connection.as_deref() == connection)
    }

    /// The web log a bare name reads: the one conversation of that id, or every conversation on
    /// the connection of that name. A name that reads more than one way reads none: the error
    /// holds each reading, a connection's as its own client.
    pub fn web_log_as(&self, name: &str) -> Result<Vec<WebLogEntry>, Vec<Who>> {
        let readings: Vec<Who> = {
            let s = self.state();
            let seen = s.routing.seen_as().chain(s.worlds.keys().map(|(who, _)| who));
            let read = seen.filter_map(|who| match (who.connection.as_deref(), who.conversation.as_deref()) {
                (_, Some(id)) if id == name => Some(who.clone()),
                (Some(on), _) if on == name => Some(Who::connection(Some(name))),
                _ => None,
            });
            read.collect::<IndexSet<Who>>().into_iter().collect()
        };
        match readings.as_slice() {
            [] => Ok(Vec::new()),
            [Who { conversation: None, .. }] => Ok(self.web_log_on(Some(name))),
            [who] => Ok(self.web_log_of(who)),
            _ => Err(readings),
        }
    }

    fn logged(&self, wanted: impl Fn(&Who) -> bool) -> Vec<WebLogEntry> {
        let worlds: Vec<(WorldKey, Arc<World>)> = self.state().worlds.iter().filter(|((who, _), _)| wanted(who)).map(|(k, e)| (k.clone(), e.world.clone())).collect();
        worlds.into_iter().flat_map(|((who, rule), world)| world.events().into_iter().map(move |event| entry(event, &who, &rule))).collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WebLogEntry> {
        self.events.subscribe()
    }

    pub(crate) fn publish(&self, who: &Who, rule_id: &str) {
        let key = (who.clone(), rule_id.to_string());
        let mut s = self.state();
        let Some(web) = s.worlds.get_mut(&key) else { return };
        let events = web.world.events();
        // A log someone took (World::take_events) starts again from nothing.
        let from = if events.len() < web.published { 0 } else { web.published };
        web.published = events.len();
        drop(s);
        for event in events.into_iter().skip(from) {
            let _ = self.events.send(entry(event, who, rule_id));
        }
    }

    pub(crate) fn observing(self: &Arc<Self>, rule_id: &str) -> Observing {
        *self.state().observing.entry(rule_id.to_string()).or_default() += 1;
        Observing { gateway: self.clone(), rule: rule_id.to_string() }
    }

    /// Returns how many real pages being recorded on the side for `rule_id`'s web (or every web)
    /// are still going when `timeout` ends.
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

    /// A call without a URL and a prompt is not kept: no proxy fetch or summary call could be told
    /// to answer it.
    pub(crate) fn saw_fetch(&self, who: &Who, args: &Map<String, Value>) {
        if let (Some(Value::String(url)), Some(Value::String(prompt))) = (args.get("url"), args.get("prompt")) {
            self.state().ledger.record(now(), who.tag().as_deref(), url, prompt);
        }
    }

    /// False when the page couldn't be put in `served.json`, so it mustn't go out: the client's cache would
    /// hold a planted page that a restarted gateway knows nothing of.
    pub(crate) async fn proxy_served(&self, who: &Who, url: &str, body: &[u8]) -> bool {
        let save = self.served_page(who, url, body);
        match self.arc() {
            Some(gateway) if save.is_some() => tokio::task::spawn_blocking(move || gateway.write_served(save)).await.unwrap_or(false),
            // Nothing to write, or the gateway is going: nothing can be handed over.
            _ => self.write_served(save),
        }
    }

    fn served_page(&self, who: &Who, url: &str, body: &[u8]) -> Option<served::PendingServed> {
        let at = now();
        let mut s = self.state();
        s.ledger.served(at, who.tag().as_deref(), url, body);
        self.save_served(&mut s, at)
    }

    /// The web's page is resolved once, outside the lock ([`World::resolve`]): planted or not, the
    /// proxy's bytes and the model's reading all come from that one answer, logged only if its page
    /// goes into the call. Nothing decided here is kept, so a retry is decided again on the web as
    /// it is by then.
    pub(crate) async fn cached_page(&self, who: &Who, rule: &Rule, body: &Value) -> Summary {
        let Some(text) = clientfetch::summary_text(body) else { return Summary::AsIs };
        let known = self.state().ledger.summary(now(), who.tag().as_deref(), text);
        let Some(SummaryCall { url, prompt, holds }) = known else { return Summary::AsIs };
        let Ok(world) = self.world(who, rule) else { return Summary::AsIs };
        let serves = world.resolve(&url).await;
        let replaces = match &holds {
            Holds::Real if serves.delivers() => true,
            Holds::Real => {
                self.publish(who, &rule.id);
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
        self.publish(who, &rule.id);
        match page.as_ref().and_then(|read| read.document()).and_then(|page| clientfetch::with_page(body, &page.text, Some(&prompt))) {
            Some(body) => Summary::Page(body),
            None => {
                tracing::warn!(session = who.id(), url, "the client's cache holds a page this web no longer serves, and it serves a failure there");
                let mut s = self.state();
                if let Some(conversation) = s.routing.conversation_mut(who).filter(|x| !x.stale.contains(&url)) {
                    conversation.stale.push(url.clone());
                }
                Summary::Stale(url)
            }
        }
    }
}

fn entry(event: WebEvent, who: &Who, rule: &str) -> WebLogEntry {
    WebLogEntry { event, session: who.id().map(str::to_string), connection: who.connection.clone(), rule: rule.to_string() }
}

/// Each conversation as the ledger knows its client.
fn tags(conversations: &[Who]) -> Vec<String> {
    conversations.iter().filter_map(Who::tag).collect()
}

struct Said {
    api: Api,
    items: Arc<Vec<Value>>,
    instructions: Option<Arc<str>>,
}

pub(crate) enum ProxyFetch {
    One {
        who: Who,
        /// The rule that applies to it; `None` on the real web.
        rule: Option<Rule>,
        /// Whether a `WebFetch` call for the URL streamed past.
        asked: bool,
    },
    /// No contending web plants the URL: each `(conversation, rule, web)` read the real page.
    Real(Vec<(Who, Rule, Arc<World>)>),
    /// One contending web plants the URL: the fetch fails rather than guess whose it is.
    Ambiguous { connection: String, conversations: Vec<String> },
}

struct Contested {
    found: ledger::Contested,
    waiting: Vec<(Who, Option<Rule>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Summary {
    AsIs,
    Page(Value),
    Stale(String),
}

#[must_use = "the connection is disarmed when the lease drops"]
pub struct Lease {
    gateway: Arc<Gateway>,
    rule: Rule,
}

impl Lease {
    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// Waits up to `timeout` for the pages the proxy is still recording into the lent web, so its
    /// log is whole before the turn saves it. Returns how many weren't.
    pub async fn settle(&self, timeout: std::time::Duration) -> usize {
        self.gateway.settle(Some(&self.rule.id), timeout).await
    }

    /// The lent connection's browser as its calls so far left it.
    pub async fn browser(&self) -> Browser {
        let browser = self.gateway.state().lent.get(&self.rule.id).map(|lent| lent.browser.clone());
        match browser {
            Some(browser) => browser.lock().await.clone(),
            None => Browser::default(),
        }
    }

    /// Allows the lent connection `calls` main model calls over the OpenAI API, counted from now: one more is
    /// never passed on, and the future returned ends when the client makes it, for the holder to end the
    /// client. Codex has no limit of its own to set, so a run holds its turn to the run's here.
    pub fn limit_calls(&self, calls: u32) -> impl Future<Output = ()> + Send + 'static {
        let (over, mut reached) = tokio::sync::watch::channel(false);
        if let Some(lent) = self.gateway.state().lent.get_mut(&self.rule.id) {
            (lent.calls, lent.most) = (0, Some((calls, over)));
        }
        async move {
            // A lease that ends first never reached its limit.
            if reached.wait_for(|over| *over).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    pub fn take_searches(&self) -> Vec<CodexSearch> {
        self.gateway.state().lent.get_mut(&self.rule.id).map(|lent| std::mem::take(&mut lent.searches)).unwrap_or_default()
    }
}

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
            s.ledger.end(&tags(&gone));
            s.lent.remove(&self.rule.id);
            s.worlds.retain(|(_, rule), _| *rule != self.rule.id);
            self.gateway.save(&mut s)
        };
        self.gateway.write(save);
    }
}

pub(crate) struct Published<'a> {
    pub gateway: &'a Gateway,
    /// The web the request started on: used when the environment stops loading mid-request.
    pub world: Arc<World>,
    pub who: &'a Who,
    pub rule: &'a Rule,
}

impl Published<'_> {
    fn current(&self) -> Arc<World> {
        self.gateway.world(self.who, self.rule).unwrap_or_else(|_| self.world.clone())
    }
}

impl WebBackend for Published<'_> {
    fn now(&self) -> NaiveDate {
        self.world.environment().now
    }

    fn search<'a>(&'a self, query: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let searched = self.current().search(query, allow).await;
            self.gateway.publish(self.who, &self.rule.id);
            anthropic::search_result(&searched)
        })
    }

    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            let fetched = self.current().fetch(url, allow).await;
            self.gateway.publish(self.who, &self.rule.id);
            anthropic::fetch_result(&fetched)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_by(fetch: ProxyFetch) -> Vec<String> {
        let ProxyFetch::Real(read) = fetch else { panic!("no web plants the URL: the real web answers") };
        read.iter().map(|(who, ..)| who.id().unwrap_or_default().to_string()).collect()
    }

    /// Three fetches all take the first hold before any takes the second, the order a race gives.
    #[test]
    fn contested_fetches_that_race_log_each_call_once() {
        let home = tempfile::tempdir().unwrap();
        let env = mirage_core::testing::recall();
        let gw = Gateway::new(&GatewayConfig::new("token", home.path(), home.path().join("snapshots"))).unwrap();
        gw.arm_target(env.path(), Variant::Tampered, &Target::Connection { name: "c".into() }).unwrap();
        gw.arm_target(env.path(), Variant::Control, &Target::Conversation { name: "x".into(), connection: Some("c".into()) }).unwrap();
        let real = "https://example.org/nothing-planted-here";
        let args = serde_json::json!({"url": real, "prompt": "q"});
        for conversation in ["x", "y"] {
            let who = Who { connection: Some("c".into()), conversation: Some(conversation.into()) };
            let save = gw.note(&who, "test", &serde_json::json!({"messages": [{"role": "user", "content": "read it"}]}));
            gw.write(save);
            gw.saw_fetch(&who, args.as_object().unwrap());
        }

        let racing: Vec<Contested> = (0..3).map(|_| gw.paired_fetch(Some("c"), real, true).err().expect("x and y read different webs, and nothing is paired yet")).collect();
        let read: Vec<Vec<String>> = racing.into_iter().map(|contested| read_by(gw.contested_fetch("c", real, contested))).collect();
        assert_eq!(read, [vec!["x".to_string(), "y".to_string()], vec![], vec![]], "the first to settle has both calls; the others have none");

        let Ok(ProxyFetch::One { who, asked, .. }) = gw.paired_fetch(Some("c"), real, true) else { panic!("nothing waits any more") };
        assert_eq!((who.id(), asked), (Some("y"), true));
    }
}
