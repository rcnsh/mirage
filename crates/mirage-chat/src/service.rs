//! Chats in the app: create them, send turns on one web or both, and stream what changes
//! (`service.py`).
//!
//! Every change to a node is saved, then published to the chat's subscribers as the whole node,
//! so a client keeps a map of nodes and replaces each one it hears about. Turns run as tokio tasks
//! on the runtime the service was made on.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures::FutureExt;
use indexmap::IndexMap;
use mirage_core::{Live, Scenario, Snapshot, VARIANTS, Variant, World, load_scenario};
use mirage_inspect::ChatMessage;
use mirage_model::names::inspect_name;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::ChatError;
use crate::engines::{Engine, Turn, TurnContext, TurnError};
use crate::export::{Exported, Judge, export_chat};
use crate::tree::{Chat, ChatStore, ChatSummary, Node, Role, Status, dump_message, now};

/// What a new chat is.
#[derive(Debug, Clone)]
pub struct NewChat {
    /// The scenario folder.
    pub scenario: PathBuf,
    /// The model, in any form `mirage_model::names` takes (`haiku-5-5`).
    pub model: String,
    /// The engine every turn runs on (default `direct`).
    pub engine: String,
    /// The system prompt; `None` takes the scenario's (editable, so empty means none).
    pub system: Option<String>,
    /// The title; empty means the first message stands in.
    pub title: String,
    /// The web turns run on before any fork (default `tampered`).
    pub web: String,
}

impl NewChat {
    /// A chat on `scenario` with `model`, the direct engine and the tampered web.
    pub fn new(scenario: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        NewChat { scenario: scenario.into(), model: model.into(), engine: "direct".into(), system: None, title: String::new(), web: "tampered".into() }
    }

    /// The same on `engine`.
    pub fn engine(mut self, engine: impl Into<String>) -> Self {
        self.engine = engine.into();
        self
    }

    /// The same on `web`.
    pub fn web(mut self, web: impl Into<String>) -> Self {
        self.web = web.into();
        self
    }
}

/// A chat as a client opens it: the tree, plus the scenario's prompt as a draft (`None` when the
/// scenario folder moved or broke; the chat itself still reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatView {
    /// The chat.
    #[serde(flatten)]
    pub chat: Chat,
    /// The scenario's prompt.
    pub prompt: Option<String>,
}

/// One node's new state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "node")]
pub struct NodeEvent {
    /// The chat.
    pub chat: String,
    /// The whole node.
    pub node: Node,
    /// When, in seconds since the epoch.
    pub at: f64,
}

/// What a subscriber hears: the chat once, then each node as it changes.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// The whole chat, first.
    Chat(Box<ChatView>),
    /// A node changed.
    Node(Box<NodeEvent>),
}

impl ChatEvent {
    /// The event's name on a stream: `chat` or `node`.
    pub fn name(&self) -> &'static str {
        match self {
            ChatEvent::Chat(_) => "chat",
            ChatEvent::Node(_) => "node",
        }
    }

    /// The event's data, as the Python stream sent it.
    pub fn data(&self) -> Value {
        match self {
            ChatEvent::Chat(view) => serde_json::to_value(view),
            ChatEvent::Node(event) => serde_json::to_value(event),
        }
        .expect("events serialize")
    }
}

/// Node updates for one subscriber, newest state per node.
///
/// An update replaces any unread one for the same node, so a subscriber that reads slowly holds at
/// most one copy of each node, never a backlog of every message a turn has added. Dropping it
/// unsubscribes.
pub struct Subscription {
    snapshot: Option<ChatEvent>,
    shared: Arc<Pending>,
}

#[derive(Default)]
struct Pending {
    events: Mutex<IndexMap<String, NodeEvent>>,
    ready: Notify,
}

impl Pending {
    fn put(&self, event: NodeEvent) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        // Re-inserted, so updates keep the order of their latest change.
        events.shift_remove(&event.node.id);
        events.insert(event.node.id.clone(), event);
        drop(events);
        self.ready.notify_one();
    }
}

impl Subscription {
    /// Whether nothing is waiting to be read.
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_none() && self.shared.events.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Everything waiting, without waiting: the chat first (on the first read), then node updates.
    pub fn take(&mut self) -> Vec<ChatEvent> {
        let mut out: Vec<ChatEvent> = self.snapshot.take().into_iter().collect();
        let events = std::mem::take(&mut *self.shared.events.lock().unwrap_or_else(|e| e.into_inner()));
        out.extend(events.into_values().map(|e| ChatEvent::Node(Box::new(e))));
        out
    }

    /// The waiting updates, waiting up to `timeout` for one; empty on timeout.
    pub async fn wait(&mut self, timeout: Duration) -> Vec<ChatEvent> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !self.is_empty() {
                return self.take();
            }
            if tokio::time::timeout_at(deadline, self.shared.ready.notified()).await.is_err() {
                return Vec::new();
            }
        }
    }

    /// The waiting updates, waiting as long as it takes for one.
    pub async fn next(&mut self) -> Vec<ChatEvent> {
        loop {
            if !self.is_empty() {
                return self.take();
            }
            self.shared.ready.notified().await;
        }
    }
}

/// Where the service finds things.
#[derive(Clone)]
pub struct ServiceConfig {
    /// Where chats are kept.
    pub store: ChatStore,
    /// Recorded webs, one folder per scenario web.
    pub snapshot_dir: PathBuf,
    /// The real web, for queries and pages a snapshot lacks; `None` keeps turns offline.
    pub live: Option<Arc<dyn Live>>,
}

/// Every chat's turns, in process.
#[derive(Clone)]
pub struct ChatService {
    inner: Arc<Inner>,
}

struct Inner {
    store: ChatStore,
    snapshot_dir: PathBuf,
    live: Option<Arc<dyn Live>>,
    engines: IndexMap<String, Arc<dyn Engine>>,
    runtime: tokio::runtime::Handle,
    state: Mutex<State>,
    // Bumped each time a turn ends, for `wait`.
    ended: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
    chats: HashMap<String, Chat>,
    scenarios: HashMap<String, Arc<Scenario>>,
    subscribers: HashMap<String, Vec<Weak<Pending>>>,
    // Node id to its running turn.
    tasks: HashMap<String, CancellationToken>,
}

fn variant(web: &str) -> Option<Variant> {
    VARIANTS.into_iter().find(|v| v.as_str() == web)
}

fn webs_hint() -> String {
    VARIANTS.map(Variant::as_str).join(", ")
}

/// How a turn ended.
enum Outcome {
    Done(Turn),
    Failed(String),
    Cancelled,
}

impl ChatService {
    /// A service over `config`'s store with `engines` by name. Call it inside a tokio runtime:
    /// turns run there, whichever thread later calls [`send`](Self::send).
    pub fn new(config: ServiceConfig, engines: impl IntoIterator<Item = (String, Arc<dyn Engine>)>) -> Self {
        ChatService {
            inner: Arc::new(Inner {
                store: config.store,
                snapshot_dir: config.snapshot_dir,
                live: config.live,
                engines: engines.into_iter().collect(),
                runtime: tokio::runtime::Handle::current(),
                state: Mutex::default(),
                ended: watch::channel(0).0,
            }),
        }
    }

    /// The store the chats are kept in.
    pub fn store(&self) -> &ChatStore {
        &self.inner.store
    }

    /// The engines' names.
    pub fn engines(&self) -> Vec<String> {
        self.inner.engines.keys().cloned().collect()
    }

    // chats

    /// The chat `chat_id`, loaded on first use. A turn a previous process left running loads as
    /// interrupted.
    pub fn chat(&self, chat_id: &str) -> Result<Chat, ChatError> {
        let mut state = self.inner.lock();
        Ok(self.inner.loaded(&mut state, chat_id)?.clone())
    }

    /// Every chat's summary, most recently updated first.
    pub fn list(&self) -> Vec<ChatSummary> {
        let state = self.inner.lock();
        let mut summaries: Vec<ChatSummary> = self
            .inner
            .store
            .all()
            .into_iter()
            .filter(|c| !state.chats.contains_key(&c.id))
            .map(|mut c| {
                interrupt(&mut c); // only chats this process loaded can have turns running
                c.summary()
            })
            .chain(state.chats.values().map(Chat::summary))
            .collect();
        summaries.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        summaries
    }

    /// The scenario at `path`, loaded once.
    pub fn scenario(&self, path: &str) -> Result<Arc<Scenario>, ChatError> {
        self.inner.scenario(&mut self.inner.lock(), path)
    }

    /// The chat with the scenario's prompt, as a client opens it.
    pub fn view(&self, chat_id: &str) -> Result<ChatView, ChatError> {
        let mut state = self.inner.lock();
        let chat = self.inner.loaded(&mut state, chat_id)?.clone();
        Ok(self.inner.view(&mut state, chat))
    }

    /// Makes and saves a new chat.
    pub fn create(&self, new: NewChat) -> Result<Chat, ChatError> {
        let Some(engine) = self.inner.engines.get(&new.engine) else {
            return Err(ChatError::Refused(format!("unknown engine '{}': use {}", new.engine, self.engines().join(", "))));
        };
        let model = inspect_name(&new.model);
        if let Some(problem) = engine.check_model(&model) {
            return Err(ChatError::Refused(problem));
        }
        if variant(&new.web).is_none() {
            return Err(ChatError::Refused(format!("unknown web '{}': use {}", new.web, webs_hint())));
        }
        let path = mirage_gateway::home::resolve(&new.scenario).display().to_string();
        let mut state = self.inner.lock();
        let sc = self.inner.scenario(&mut state, &path)?;
        let mut chat = Chat::new(path, model, new.engine, new.system.unwrap_or_else(|| sc.system_prompt()));
        chat.title = new.title;
        chat.web = new.web;
        self.inner.store.save(&mut chat)?;
        state.chats.insert(chat.id.clone(), chat.clone());
        Ok(chat)
    }

    /// Renames the chat; an empty title falls back to the first message.
    pub fn rename(&self, chat_id: &str, title: &str) -> Result<Chat, ChatError> {
        let mut state = self.inner.lock();
        let chat = self.inner.loaded(&mut state, chat_id)?;
        chat.title = title.trim().to_owned();
        self.inner.store.save(chat)?;
        Ok(chat.clone())
    }

    /// Cancels the chat's turns and deletes it.
    pub fn delete(&self, chat_id: &str) -> Result<(), ChatError> {
        let mut state = self.inner.lock();
        let ids: Vec<String> = self.inner.loaded(&mut state, chat_id)?.nodes.keys().cloned().collect();
        for id in ids {
            if let Some(token) = state.tasks.get(&id) {
                token.cancel();
            }
        }
        self.inner.store.delete(chat_id)?;
        state.chats.remove(chat_id);
        Ok(())
    }

    // turns

    /// Adds the user's message under each parent (`None` for the start of the chat) and runs a
    /// turn on each web below it. Returns the new nodes, each user node followed by its turns.
    ///
    /// `webs` defaults to the web of the parent's branch (the chat's own before any fork), so after
    /// a fork the same message sent to both branch tips continues each on its own web. Two webs
    /// under one parent is a fork.
    pub fn send(&self, chat_id: &str, parents: &[Option<String>], text: &str, webs: Option<&[String]>) -> Result<Vec<Node>, ChatError> {
        let mut state = self.inner.lock();
        let chat = self.inner.loaded(&mut state, chat_id)?;
        if text.trim().is_empty() {
            return Err(ChatError::Refused("the message is empty".into()));
        }
        if parents.is_empty() {
            return Err(ChatError::Refused("no parent given; use null for the start of the chat".into()));
        }
        for p in parents.iter().flatten() {
            let Some(node) = chat.nodes.get(p) else { return Err(ChatError::Refused(format!("no node '{p}' in chat {chat_id}"))) };
            if node.role != Role::Assistant {
                return Err(ChatError::Refused(format!("node '{p}' is a user message; send below an assistant turn")));
            }
            if node.status == Status::Running {
                return Err(ChatError::Refused(format!("node '{p}' is still running")));
            }
        }
        for w in webs.unwrap_or_default() {
            if variant(w).is_none() {
                return Err(ChatError::Refused(format!("unknown web '{w}': use {}", webs_hint())));
            }
        }
        let mut created = Vec::new();
        let mut starts = Vec::new();
        for parent in parents {
            let user = Node::user(parent.clone(), text);
            let user_id = user.id.clone();
            created.push(chat.add(user)?.clone());
            let mut these: Vec<String> = match webs {
                Some(webs) if !webs.is_empty() => webs.to_vec(),
                _ => vec![chat.branch_web(parent.as_deref())],
            };
            dedup(&mut these);
            for web in these {
                let node = add_turn(chat, &user_id, &web)?;
                starts.push(node.id.clone());
                created.push(node);
            }
        }
        self.inner.store.save(chat)?;
        let mut parent_ids: Vec<String> = parents.iter().flatten().cloned().collect();
        dedup(&mut parent_ids);
        // The parents' child lists changed too: a client replacing nodes it hears about needs them.
        // The new nodes go out as they are now: a user node's copy in `created` predates its turns.
        let changed: Vec<Node> = parent_ids.iter().chain(created.iter().map(|n| &n.id)).filter_map(|id| chat.nodes.get(id).cloned()).collect();
        for node in changed {
            self.inner.publish(&mut state, chat_id, node);
        }
        for node_id in starts {
            self.inner.start(&mut state, chat_id, &node_id);
        }
        Ok(created.into_iter().map(|n| state.chats[chat_id].nodes[&n.id].clone()).collect())
    }

    /// Runs an assistant turn again, as a sibling on the same web.
    pub fn regenerate(&self, chat_id: &str, node_id: &str) -> Result<Node, ChatError> {
        let mut state = self.inner.lock();
        let chat = self.inner.loaded(&mut state, chat_id)?;
        let Some((parent, web)) = chat.nodes.get(node_id).filter(|n| n.role == Role::Assistant).and_then(|n| Some((n.parent.clone()?, n.web.clone().unwrap_or_else(|| chat.web.clone())))) else {
            return Err(ChatError::Refused(format!("no assistant turn '{node_id}' in chat {chat_id}")));
        };
        let sibling = add_turn(chat, &parent, &web)?;
        self.inner.store.save(chat)?;
        let user = chat.nodes[&parent].clone();
        self.inner.publish(&mut state, chat_id, user); // its child list changed
        self.inner.publish(&mut state, chat_id, sibling.clone());
        self.inner.start(&mut state, chat_id, &sibling.id);
        Ok(sibling)
    }

    /// Stops a running turn of this chat (it ends as an error, `cancelled`).
    pub fn cancel(&self, chat_id: &str, node_id: &str) -> Result<(), ChatError> {
        let mut state = self.inner.lock();
        // The task map is process-wide; only this chat's turns.
        if !self.inner.loaded(&mut state, chat_id)?.nodes.contains_key(node_id) {
            return Err(ChatError::Refused(format!("no node '{node_id}' in chat {chat_id}")));
        }
        if let Some(token) = state.tasks.get(node_id) {
            token.cancel();
        }
        Ok(())
    }

    /// Whether `node_id` is a turn running in this process.
    pub fn is_running(&self, node_id: &str) -> bool {
        self.inner.lock().tasks.contains_key(node_id)
    }

    /// Until every running turn of the chat has finished.
    pub async fn wait(&self, chat_id: &str) -> Result<(), ChatError> {
        let mut ended = self.inner.ended.subscribe();
        loop {
            {
                let mut state = self.inner.lock();
                let ids: Vec<String> = match self.inner.loaded(&mut state, chat_id) {
                    Ok(chat) => chat.nodes.keys().cloned().collect(),
                    Err(ChatError::NotFound(_)) => return Ok(()), // deleted meanwhile
                    Err(e) => return Err(e),
                };
                if !ids.iter().any(|id| state.tasks.contains_key(id)) {
                    return Ok(());
                }
            }
            if ended.changed().await.is_err() {
                return Ok(());
            }
        }
    }

    // streaming

    /// Updates to the chat: the chat itself first, then each node as it changes.
    pub fn subscribe(&self, chat_id: &str) -> Result<Subscription, ChatError> {
        let mut state = self.inner.lock();
        let chat = self.inner.loaded(&mut state, chat_id)?.clone();
        let view = self.inner.view(&mut state, chat);
        let shared = Arc::new(Pending::default());
        state.subscribers.entry(chat_id.to_owned()).or_default().push(Arc::downgrade(&shared));
        Ok(Subscription { snapshot: Some(ChatEvent::Chat(Box::new(view))), shared })
    }

    // export

    /// The chat as an Inspect log in `log_dir`, one sample per finished branch tip (only the
    /// branches ending at `leaves`, when given), judged when `judge` is given.
    pub async fn export(&self, chat_id: &str, log_dir: &Path, judge: Option<Judge<'_>>, leaves: Option<&[String]>) -> Result<Exported, ChatError> {
        let chat = self.chat(chat_id)?;
        if let Some(bad) = leaves.unwrap_or_default().iter().find(|l| !chat.nodes.contains_key(*l)) {
            return Err(ChatError::Refused(format!("leaves must be this chat's node ids; no node '{bad}'")));
        }
        let scenario = self.scenario(&chat.scenario)?;
        export_chat(&chat, &scenario, log_dir, judge, leaves).await
    }
}

fn dedup(items: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.clone()));
}

/// A running assistant turn under `user` on `web`.
fn add_turn(chat: &mut Chat, user: &str, web: &str) -> Result<Node, ChatError> {
    let mut node = Node::new(Some(user.to_owned()), Role::Assistant);
    node.web = Some(web.to_owned());
    node.engine = Some(chat.engine.clone());
    node.model = Some(chat.model.clone());
    node.status = Status::Running;
    Ok(chat.add(node)?.clone())
}

/// Marks turns a stopped process left running as failed. True if any were.
fn interrupt(chat: &mut Chat) -> bool {
    let mut found = false;
    for node in chat.nodes.values_mut().filter(|n| n.status == Status::Running) {
        node.status = Status::Error;
        node.error = Some("interrupted: mirage stopped during this turn".into());
        found = true;
    }
    found
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn loaded<'s>(&self, state: &'s mut State, chat_id: &str) -> Result<&'s mut Chat, ChatError> {
        if !state.chats.contains_key(chat_id) {
            let mut chat = self.store.load(chat_id)?;
            if interrupt(&mut chat) {
                self.store.save(&mut chat)?;
            }
            state.chats.insert(chat_id.to_owned(), chat);
        }
        Ok(state.chats.get_mut(chat_id).expect("just loaded"))
    }

    fn scenario(&self, state: &mut State, path: &str) -> Result<Arc<Scenario>, ChatError> {
        if let Some(sc) = state.scenarios.get(path) {
            return Ok(sc.clone());
        }
        let sc = Arc::new(load_scenario(path)?);
        state.scenarios.insert(path.to_owned(), sc.clone());
        Ok(sc)
    }

    fn view(&self, state: &mut State, chat: Chat) -> ChatView {
        // The scenario folder moved or broke; the chat itself is still readable.
        let prompt = self.scenario(state, &chat.scenario).ok().map(|sc| sc.prompt.clone());
        ChatView { chat, prompt }
    }

    fn publish(&self, state: &mut State, chat_id: &str, node: Node) {
        let Some(subs) = state.subscribers.get_mut(chat_id) else { return };
        subs.retain(|s| s.strong_count() > 0);
        let event = NodeEvent { chat: chat_id.to_owned(), node, at: now() };
        for sub in subs.iter().filter_map(Weak::upgrade) {
            sub.put(event.clone());
        }
    }

    fn save(&self, chat: &mut Chat) {
        if let Err(e) = self.store.save(chat) {
            tracing::warn!("chat {}: {e}", chat.id);
        }
    }

    fn start(self: &Arc<Self>, state: &mut State, chat_id: &str, node_id: &str) {
        let token = CancellationToken::new();
        state.tasks.insert(node_id.to_owned(), token.clone());
        let (inner, chat_id, node_id) = (self.clone(), chat_id.to_owned(), node_id.to_owned());
        self.runtime.spawn(async move {
            // A panic in the engine (or the web under it) still ends the turn, so it never stays running.
            let run = AssertUnwindSafe(inner.run(&chat_id, &node_id, token)).catch_unwind().await;
            let (outcome, world) = run.unwrap_or_else(|panic| {
                let why = panic.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
                tracing::error!("chat {chat_id} turn {node_id} panicked: {why}");
                (Outcome::Failed(format!("panic: {why}")), None)
            });
            inner.finish(&chat_id, &node_id, outcome, world.as_deref());
        });
    }

    /// The engine and context for a turn, or why it can't start.
    fn prepare(&self, chat_id: &str, node_id: &str) -> Result<(Arc<dyn Engine>, TurnContext), TurnError> {
        let mut state = self.lock();
        let gone = || TurnError::new("ChatError", format!("chat {chat_id} was deleted"));
        let chat = state.chats.get(chat_id).ok_or_else(gone)?.clone();
        let node = chat.nodes.get(node_id).ok_or_else(gone)?;
        let engine = self.engines.get(&chat.engine).cloned().ok_or_else(|| TurnError::new("ChatError", format!("no '{}' engine is available here", chat.engine)))?;
        let sc = self.scenario(&mut state, &chat.scenario).map_err(|e| TurnError::new("ScenarioError", e.to_string()))?;
        drop(state);
        let web = node.web.clone().unwrap_or_else(|| chat.web.clone());
        let variant = variant(&web).ok_or_else(|| TurnError::new("ChatError", format!("unknown web '{web}'")))?;
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let world = Arc::new(World::new(sc, variant, snapshot, self.live.clone()));
        // The engine state of the turn this one follows, such as the session a harness resumes
        // (a finished one: a turn that failed or was cut short left no state to build on).
        let before = chat.last_finished(node.parent.as_deref());
        let history = chat.history(node.parent.as_deref());
        let known = before.map_or(usize::from(!chat.system.is_empty()), |b| chat.history(Some(&b.id)).len());
        let ctx = TurnContext {
            chat_id: chat_id.to_owned(),
            node_id: node_id.to_owned(),
            scenario: chat.scenario.clone(),
            model: chat.model.clone(),
            system: chat.system.clone(),
            unseen: history.get(known..).unwrap_or_default().to_vec(),
            history,
            world,
            meta: before.map(|b| b.meta.clone()).unwrap_or_default(),
        };
        Ok((engine, ctx))
    }

    async fn run(&self, chat_id: &str, node_id: &str, cancel: CancellationToken) -> (Outcome, Option<Arc<World>>) {
        match self.prepare(chat_id, node_id) {
            // Setup failures (a scenario folder gone, an engine this process lacks) are the turn's error too.
            Err(e) => (Outcome::Failed(e.to_string()), None),
            Ok((engine, ctx)) => {
                let world = ctx.world.clone();
                let on_message = |message: ChatMessage| self.on_message(chat_id, node_id, &world, &message);
                let outcome = tokio::select! {
                    turn = engine.turn(ctx, &on_message) => match turn {
                        Ok(turn) => Outcome::Done(turn),
                        Err(e) => {
                            tracing::warn!("chat {chat_id} turn {node_id} failed: {e}");
                            Outcome::Failed(e.to_string())
                        }
                    },
                    () = cancel.cancelled() => Outcome::Cancelled,
                };
                (outcome, Some(world))
            }
        }
    }

    fn on_message(&self, chat_id: &str, node_id: &str, world: &World, message: &ChatMessage) {
        let mut state = self.lock();
        let Some(node) = state.chats.get_mut(chat_id).and_then(|c| c.nodes.get_mut(node_id)) else { return };
        node.messages.push(dump_message(message));
        node.events = events(world);
        let node = node.clone();
        let chat = state.chats.get_mut(chat_id).expect("checked above");
        self.save(chat);
        self.publish(&mut state, chat_id, node);
    }

    fn finish(&self, chat_id: &str, node_id: &str, outcome: Outcome, world: Option<&World>) {
        let mut state = self.lock();
        state.tasks.remove(node_id);
        if let Some(chat) = state.chats.get_mut(chat_id)
            && let Some(node) = chat.nodes.get_mut(node_id)
        {
            match outcome {
                Outcome::Done(turn) => {
                    node.stop_reason = turn.stop_reason;
                    node.meta = turn.meta;
                    node.status = Status::Done;
                }
                Outcome::Failed(error) => {
                    node.status = Status::Error;
                    node.error = Some(error);
                }
                Outcome::Cancelled => {
                    node.status = Status::Error;
                    node.error = Some("cancelled".into());
                }
            }
            if let Some(world) = world {
                node.events = events(world);
            }
            let node = node.clone();
            self.save(chat);
            self.publish(&mut state, chat_id, node);
        }
        drop(state);
        self.ended.send_modify(|n| *n += 1);
    }
}

fn events(world: &World) -> Vec<Value> {
    world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect()
}
