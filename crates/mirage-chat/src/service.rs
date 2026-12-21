//! Chats in the app: create them, send turns on one web or both, and stream what changes.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures::FutureExt;
use indexmap::IndexMap;
use mirage_core::library::today;
use mirage_core::{Environment, Live, Snapshot, VARIANTS, Variant, World};
use mirage_eval::Routed;
use mirage_eval::probe::Probed;
use mirage_eval::settle::Read;
use mirage_inspect::ChatMessage;
use mirage_model::names::inspect_name;
use mirage_model::reasoning;
use mirage_model::{Origin, Profile, Reasoning};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::ChatError;
use crate::client::Client;
use crate::engines::{Engine, Turn, TurnContext, TurnError};
use crate::export::{Exported, Judge, export_chat};
use crate::tree::{Chat, ChatStore, ChatSummary, ClientPrompt, Node, Role, RunningTurn, Status, StoreLock, dump_message, now};

#[derive(Debug, Clone)]
pub struct NewChat {
    pub environment: PathBuf,
    pub model: String,
    pub engine: String,
    /// The system prompt; `None` takes the environment's (editable, so empty means none).
    pub system: Option<String>,
    pub client_prompt: ClientPrompt,
    /// As asked; a chat on the API with none runs on the profile its model has, over its route where one was
    /// read.
    pub profile: Option<Profile>,
    /// The API to speak to an endpoint's model in; None is the endpoint's first.
    pub api: Option<mirage_model::Api>,
    /// What [`ChatService::read_route`] settled for this chat's model. With none, an endpoint's model runs
    /// neutral on the plain request, as one whose route had nothing to read.
    pub route: Option<Probed>,
    pub title: String,
    pub web: String,
}

impl NewChat {
    pub fn new(environment: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        NewChat {
            environment: environment.into(),
            model: model.into(),
            engine: crate::engines::DIRECT.into(),
            system: None,
            client_prompt: ClientPrompt::Keep,
            profile: None,
            api: None,
            route: None,
            title: String::new(),
            web: "tampered".into(),
        }
    }

    pub fn api(mut self, api: Option<mirage_model::Api>) -> Self {
        self.api = api;
        self
    }

    pub fn route(mut self, route: Option<Probed>) -> Self {
        self.route = route;
        self
    }

    pub fn engine(mut self, engine: impl Into<String>) -> Self {
        self.engine = engine.into();
        self
    }

    pub fn web(mut self, web: impl Into<String>) -> Self {
        self.web = web.into();
        self
    }

    pub fn client_prompt(mut self, client_prompt: ClientPrompt) -> Self {
        self.client_prompt = client_prompt;
        self
    }

    pub fn profile(mut self, profile: Option<Profile>) -> Self {
        self.profile = profile;
        self
    }
}

/// A chat as a client opens it; `prompt` is `None` when the environment folder moved or broke.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatView {
    #[serde(flatten)]
    pub chat: Chat,
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "node")]
pub struct NodeEvent {
    pub chat: String,
    pub node: Node,
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// A turn this process ran ended, and its end isn't in the chat file: saving it failed. The file
/// still shows the turn running until a reader finds no process running it and marks it
/// interrupted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "unsaved")]
pub struct UnsavedTurn {
    pub chat: String,
    pub node: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    Chat(Box<ChatView>),
    Node(Box<NodeEvent>),
    Unsaved(Box<UnsavedTurn>),
    /// The chat was deleted; nothing more comes.
    Gone(String),
}

impl ChatEvent {
    pub fn name(&self) -> &'static str {
        match self {
            ChatEvent::Chat(_) => "chat",
            ChatEvent::Node(_) => "node",
            ChatEvent::Unsaved(_) => "unsaved",
            ChatEvent::Gone(_) => "gone",
        }
    }

    pub fn data(&self) -> Value {
        match self {
            ChatEvent::Chat(view) => serde_json::to_value(view),
            ChatEvent::Node(event) => serde_json::to_value(event),
            ChatEvent::Unsaved(turn) => serde_json::to_value(turn),
            ChatEvent::Gone(chat) => Ok(serde_json::json!({"type": "gone", "chat": chat})),
        }
        .expect("events serialize")
    }
}

/// An update replaces any unread one for the same node, and a whole-chat reload every unread update it includes,
/// so a slow subscriber holds at most one copy of each node. Dropping it unsubscribes.
pub struct Subscription {
    snapshot: Option<ChatEvent>,
    shared: Arc<Pending>,
    chat: String,
    service: Weak<Inner>,
    known: Option<String>,
    gone: bool,
}

#[derive(Default)]
struct Pending {
    events: Mutex<Queue>,
    ready: Notify,
    /// `Gone` has been queued: it is said once.
    gone: std::sync::atomic::AtomicBool,
}

/// A reload is read under the store lock and queued before that lock goes, so every node update
/// already queued came from a save it includes, and every later save is queued after it: a
/// reload replaces the queued nodes (and any older reload), and nodes that follow it stay after
/// it, so a slow reader never ends on a reload older than the nodes it read.
#[derive(Default)]
struct Queue {
    reload: Option<ChatEvent>,
    nodes: IndexMap<String, NodeEvent>,
    other: Vec<ChatEvent>,
}

impl Pending {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.events.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(&self, event: NodeEvent) {
        let mut queue = self.queue();
        // Re-inserted, so updates keep the order of their latest change.
        queue.nodes.shift_remove(&event.node.id);
        queue.nodes.insert(event.node.id.clone(), event);
        drop(queue);
        self.ready.notify_one();
    }

    fn put_other(&self, event: ChatEvent) {
        if matches!(event, ChatEvent::Gone(_)) && self.gone.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut queue = self.queue();
        if matches!(event, ChatEvent::Chat(_)) {
            queue.nodes.clear();
            queue.reload = Some(event);
        } else {
            queue.other.push(event);
        }
        drop(queue);
        self.ready.notify_one();
    }
}

const POLL: Duration = Duration::from_millis(500);

impl Subscription {
    pub fn is_empty(&self) -> bool {
        let queue = self.shared.queue();
        self.snapshot.is_none() && queue.reload.is_none() && queue.nodes.is_empty() && queue.other.is_empty()
    }

    pub fn take(&mut self) -> Vec<ChatEvent> {
        let queue = std::mem::take(&mut *self.shared.queue());
        // A reload is newer than the chat the subscription opened with.
        let first = queue.reload.or(self.snapshot.take());
        self.snapshot = None;
        let mut out: Vec<ChatEvent> = first.into_iter().collect();
        out.extend(queue.nodes.into_values().map(|e| ChatEvent::Node(Box::new(e))));
        out.extend(queue.other);
        for event in &out {
            match event {
                ChatEvent::Chat(view) if view.revision.is_some() => self.known = view.revision.clone(),
                ChatEvent::Node(node) if node.revision.is_some() => self.known = node.revision.clone(),
                ChatEvent::Gone(_) => self.gone = true,
                _ => {}
            }
        }
        out
    }

    async fn check(&mut self) {
        let Some(inner) = self.service.upgrade().filter(|_| !self.gone) else { return };
        let (chat, known, shared) = (self.chat.clone(), self.known.clone(), self.shared.clone());
        if inner.blocking(move |inner| inner.check(&chat, known.as_deref(), &shared)).await {
            self.gone = true;
        }
    }

    pub async fn wait(&mut self, timeout: Duration) -> Vec<ChatEvent> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !self.is_empty() {
                return self.take();
            }
            self.check().await;
            if !self.is_empty() {
                return self.take();
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Vec::new();
            }
            let _ = tokio::time::timeout_at(deadline.min(now + POLL), self.shared.ready.notified()).await;
        }
    }

    /// Nothing comes after `Gone`, so once that is taken this waits for ever.
    pub async fn next(&mut self) -> Vec<ChatEvent> {
        loop {
            let events = self.wait(POLL).await;
            if !events.is_empty() {
                return events;
            }
        }
    }
}

#[derive(Clone)]
pub struct ServiceConfig {
    pub store: ChatStore,
    pub snapshot_dir: PathBuf,
    /// The real web, for queries and pages a snapshot lacks; `None` keeps turns offline.
    pub live: Option<Arc<dyn Live>>,
}

#[derive(Clone)]
pub struct ChatService {
    inner: Arc<Inner>,
}

struct Inner {
    store: ChatStore,
    /// The revision of each chat file this service last saved, so a subscription can tell its
    /// own process's changes (published as nodes) from another's.
    saved: Mutex<HashMap<String, String>>,
    summaries: Mutex<HashMap<String, Listed>>,
    snapshot_dir: PathBuf,
    live: Option<Arc<dyn Live>>,
    engines: IndexMap<String, Arc<dyn Engine>>,
    runtime: tokio::runtime::Handle,
    state: Mutex<State>,
    ended: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
    environments: HashMap<String, (Arc<Environment>, String)>,
    subscribers: HashMap<String, Vec<Weak<Pending>>>,
    tasks: HashMap<String, (String, CancellationToken)>,
}

struct Listed {
    revision: String,
    summary: ChatSummary,
    running: Vec<String>,
}

fn variant(web: &str) -> Option<Variant> {
    VARIANTS.into_iter().find(|v| v.as_str() == web)
}

fn webs_hint() -> String {
    VARIANTS.map(Variant::as_str).join(", ")
}

enum Outcome {
    Done(Turn),
    Failed(String),
    Cancelled,
}

/// A turn ready to run.
struct Prepared {
    engine: Arc<dyn Engine>,
    origin: Origin,
    /// The version of the tools a direct turn gives its model ([`mirage_eval::tools_version`]).
    tools: Option<&'static str>,
    ctx: TurnContext,
}

/// How a turn ended, with what its node keeps however it did.
struct Ended {
    outcome: Outcome,
    world: Option<Arc<World>>,
    level: Option<String>,
    tools: Option<&'static str>,
    keys: Option<Value>,
}

impl Ended {
    /// A turn that ended before it had a web.
    fn early(error: String) -> Self {
        Ended { outcome: Outcome::Failed(error), world: None, level: None, tools: None, keys: None }
    }
}

struct Added {
    message: ChatMessage,
    events: Vec<Value>,
    digest: String,
}

impl ChatService {
    /// Call it inside a tokio runtime: turns run there, whichever thread later calls [`send`](Self::send).
    pub fn new(config: ServiceConfig, engines: impl IntoIterator<Item = (String, Arc<dyn Engine>)>) -> Self {
        ChatService {
            inner: Arc::new(Inner {
                store: config.store,
                saved: Mutex::default(),
                summaries: Mutex::default(),
                snapshot_dir: config.snapshot_dir,
                live: config.live,
                engines: engines.into_iter().collect(),
                runtime: tokio::runtime::Handle::current(),
                state: Mutex::default(),
                ended: watch::channel(0).0,
            }),
        }
    }

    pub fn store(&self) -> &ChatStore {
        &self.inner.store
    }

    pub fn engines(&self) -> Vec<String> {
        self.inner.engines.keys().cloned().collect()
    }

    pub fn chat(&self, chat_id: &str) -> Result<Chat, ChatError> {
        self.inner.read(chat_id)
    }

    pub fn list(&self) -> Vec<ChatSummary> {
        let store = &self.inner.store;
        // Under the lock, so a turn that just ended isn't read as running with its lock gone.
        let _lock = store.lock();
        let ids = store.ids();
        let mut cache = self.inner.summaries.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|id, _| ids.contains(id));
        let mut summaries = Vec::with_capacity(ids.len());
        for id in ids {
            let Ok(revision) = store.revision(&id) else { continue };
            if let Some(c) = cache.get(&id).filter(|c| c.revision == revision && c.running.iter().all(|n| store.is_running(n))) {
                summaries.push(c.summary.clone());
                continue;
            }
            let Ok(mut chat) = store.load(&id) else {
                cache.remove(&id);
                continue;
            };
            self.inner.interrupt_orphans(&mut chat);
            let running = chat.nodes.values().filter(|n| n.status == Status::Running).map(|n| n.id.clone()).collect();
            let summary = chat.summary();
            cache.insert(id, Listed { revision, summary: summary.clone(), running });
            summaries.push(summary);
        }
        summaries.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        summaries
    }

    pub fn environment(&self, path: &str) -> Result<Arc<Environment>, ChatError> {
        self.inner.environment(&mut self.inner.lock(), path)
    }

    pub fn view(&self, chat_id: &str) -> Result<ChatView, ChatError> {
        self.inner.read_view(chat_id)
    }

    pub fn revision(&self, chat_id: &str) -> Result<String, ChatError> {
        self.inner.store.revision(chat_id)
    }

    /// `new`'s engine and its model on its route, or why the engine can't run it.
    fn subject(&self, new: &NewChat) -> Result<(Arc<dyn Engine>, Routed), ChatError> {
        let Some(engine) = self.inner.engines.get(&new.engine) else {
            return Err(ChatError::Refused(format!("unknown engine '{}': use {}", new.engine, self.engines().join(", "))));
        };
        let routed = Routed { model: inspect_name(&new.model), engine: Client::engine_named(&new.engine), api: new.api };
        if let Some(problem) = engine.check_model(&routed.model) {
            return Err(ChatError::Refused(problem));
        }
        if new.api.is_some() {
            routed.check().map_err(ChatError::Refused)?;
        }
        Ok((engine.clone(), routed))
    }

    fn search(&self) -> Option<mirage_core::SearchProvider> {
        self.inner.live.as_ref().and_then(|live| live.provider())
    }

    /// What `new`'s model's route settles, for [`NewChat::route`]: read and probed once, with the calls a run's
    /// probe makes, before the chat is made. None for a model with no route to read. A model sure to run on the
    /// neutral profile is refused a search that can't answer it before any call.
    pub async fn read_route(&self, new: &NewChat) -> Result<Option<Probed>, ChatError> {
        let (engine, routed) = self.subject(new)?;
        let ahead = routed.settle(new.profile, Read::Ahead).map_err(ChatError::Refused)?;
        if let Some(problem) = ahead.search_problem(&routed.model, self.search(), "chat offline") {
            return Err(ChatError::Refused(problem));
        }
        engine.route(&routed.model, new.api, new.profile).await.map_err(ChatError::Refused)
    }

    pub fn create(&self, new: NewChat) -> Result<Chat, ChatError> {
        let (_, routed) = self.subject(&new)?;
        let model = routed.model.clone();
        if let Some(probed) = &new.route {
            let route = &probed.route.route;
            let other = mirage_model::names::endpoint(&model) != Some((route.host.clone(), route.slug.as_str())) || new.api.is_some_and(|api| api != route.api);
            if other || new.profile.is_some_and(|asked| asked != probed.profile.profile) {
                let profile = probed.profile.profile;
                return Err(ChatError::Refused(format!("the route read is {}/{}'s in the {} API for the {profile} profile, not this chat's", route.host, route.slug, route.api.as_str())));
            }
        }
        if variant(&new.web).is_none() {
            return Err(ChatError::Refused(format!("unknown web '{}': use {}", new.web, webs_hint())));
        }
        let path = mirage_core::os::resolve(&new.environment).display().to_string();
        let sc = self.inner.environment(&mut self.inner.lock(), &path)?;
        let system = new.system.unwrap_or_else(|| Client::engine_named(&new.engine).dated((*sc).clone(), today()).system_prompt());
        if let Some(problem) = client_prompt_refusal(&new.engine, new.client_prompt, &system) {
            return Err(ChatError::Refused(problem));
        }
        let tools = routed.settle(new.profile, new.route.as_ref().map_or(Read::Never, Read::Probed)).map_err(ChatError::Refused)?;
        if let Some(problem) = tools.search_problem(&model, self.search(), "chat offline") {
            return Err(ChatError::Refused(problem));
        }
        let mut chat = Chat::new(path, model, new.engine, system);
        chat.client_prompt = new.client_prompt;
        chat.profile = tools.profile;
        chat.api = new.route.as_ref().map(|probed| probed.route.route.api).or(new.api);
        chat.route = new.route.map(|probed| probed.route);
        chat.title = new.title;
        chat.web = new.web;
        let _lock = self.inner.store.lock()?;
        self.inner.save(&mut chat)?;
        Ok(chat)
    }

    pub fn rename(&self, chat_id: &str, title: &str) -> Result<Chat, ChatError> {
        let (chat, (), _, _held) = self.inner.update(chat_id, |chat| {
            chat.title = title.trim().to_owned();
            Ok(())
        })?;
        Ok(chat)
    }

    pub fn delete(&self, chat_id: &str) -> Result<(), ChatError> {
        let (ids, engine, turns): (Vec<String>, String, Vec<Map<String, Value>>) = {
            let _lock = self.inner.store.lock()?;
            let chat = self.inner.store.load(chat_id)?;
            self.inner.store.delete(chat_id)?;
            (chat.nodes.keys().cloned().collect(), chat.engine, chat.nodes.into_values().map(|node| node.meta).collect())
        };
        if let Some(engine) = self.inner.engines.get(&engine) {
            engine.forget(&turns);
        }
        // This process's turns stop now; another process's turns notice the file gone within
        // `POLL`, or at their next save, and stop too.
        let mut state = self.inner.lock();
        for id in ids {
            if let Some((_, token)) = state.tasks.get(&id) {
                token.cancel();
            }
        }
        self.inner.publish_other(&mut state, chat_id, ChatEvent::Gone(chat_id.to_owned()));
        Ok(())
    }

    /// Returns the new nodes, each user node followed by its turns. `webs` defaults to the parent branch's web,
    /// so a message sent to both tips of a fork continues each on its own web.
    pub fn send(&self, chat_id: &str, parents: &[Option<String>], text: &str, webs: Option<&[String]>) -> Result<Vec<Node>, ChatError> {
        self.send_at(chat_id, None, parents, text, webs, &Reasoning::Default)
    }

    /// Refused with [`ChatError::Changed`] unless the chat file is still at revision `seen`, the copy the caller
    /// worked out `parents` from. Compared under the store lock, so no save falls between the check and the send.
    /// `reasoning` is the level each new turn asks of the chat's model, checked against its levels as the turn
    /// starts.
    pub fn send_at(&self, chat_id: &str, seen: Option<&str>, parents: &[Option<String>], text: &str, webs: Option<&[String]>, reasoning: &Reasoning) -> Result<Vec<Node>, ChatError> {
        let (chat, (created, starts), revision, held) = self.inner.update_at(chat_id, seen, |chat| self.inner.add_message(chat, chat_id, parents, text, webs, reasoning))?;
        let mut parent_ids: Vec<String> = parents.iter().flatten().cloned().collect();
        dedup(&mut parent_ids);
        // The parents' child lists changed too: a client replacing nodes it hears about needs them.
        // The new nodes go out as they are now: a user node's copy in `created` predates its turns.
        let changed: Vec<Node> = parent_ids.iter().chain(created.iter().map(|n| &n.id)).filter_map(|id| chat.nodes.get(id).cloned()).collect();
        let mut state = self.inner.lock();
        for node in changed {
            self.inner.publish(&mut state, chat_id, node, revision.clone());
        }
        drop(held);
        for (node_id, running) in starts {
            self.inner.start(&mut state, chat_id, &node_id, running);
        }
        Ok(created.into_iter().map(|n| chat.nodes[&n.id].clone()).collect())
    }
}

impl Inner {
    /// Adds `send`'s user message and turns to `chat`: the new nodes, and each turn to start with
    /// its running mark (taken before the chat saves it as running).
    #[allow(clippy::type_complexity)]
    fn add_message(
        &self,
        chat: &mut Chat,
        chat_id: &str,
        parents: &[Option<String>],
        text: &str,
        webs: Option<&[String]>,
        reasoning: &Reasoning,
    ) -> Result<(Vec<Node>, Vec<(String, RunningTurn)>), ChatError> {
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
                let node = add_turn(chat, &user_id, &web, reasoning)?;
                starts.push((node.id.clone(), self.store.mark_running(&node.id)?));
                created.push(node);
            }
        }
        Ok((created, starts))
    }
}

impl ChatService {
    /// A new turn beside `node_id`, at the level it asked for.
    pub fn regenerate(&self, chat_id: &str, node_id: &str) -> Result<Node, ChatError> {
        self.regenerate_at(chat_id, node_id, None)
    }

    /// A new turn beside `node_id`, at `reasoning` where given (the same message at another level), else at the
    /// level it asked for.
    pub fn regenerate_at(&self, chat_id: &str, node_id: &str, reasoning: Option<&Reasoning>) -> Result<Node, ChatError> {
        let (chat, (parent, sibling, running), revision, held) = self.inner.update(chat_id, |chat| {
            let Some((parent, web, asked)) =
                chat.nodes.get(node_id).filter(|n| n.role == Role::Assistant).and_then(|n| Some((n.parent.clone()?, n.web.clone().unwrap_or_else(|| chat.web.clone()), n.reasoning.clone())))
            else {
                return Err(ChatError::Refused(format!("no assistant turn '{node_id}' in chat {chat_id}")));
            };
            let reasoning = reasoning.cloned().unwrap_or(asked);
            let sibling = add_turn(chat, &parent, &web, &reasoning)?;
            let running = self.inner.store.mark_running(&sibling.id)?;
            Ok((parent, sibling, running))
        })?;
        let mut state = self.inner.lock();
        self.inner.publish(&mut state, chat_id, chat.nodes[&parent].clone(), revision.clone());
        self.inner.publish(&mut state, chat_id, sibling.clone(), revision);
        drop(held);
        self.inner.start(&mut state, chat_id, &sibling.id, running);
        Ok(sibling)
    }

    pub fn cancel(&self, chat_id: &str, node_id: &str) -> Result<(), ChatError> {
        // The task map is process-wide; only this chat's turns.
        if !self.inner.read(chat_id)?.nodes.contains_key(node_id) {
            return Err(ChatError::Refused(format!("no node '{node_id}' in chat {chat_id}")));
        }
        if let Some((_, token)) = self.inner.lock().tasks.get(node_id) {
            token.cancel();
        }
        Ok(())
    }

    pub fn running_here(&self) -> usize {
        self.inner.lock().tasks.len()
    }

    /// A turn started while it waits is waited for too.
    pub async fn idle(&self) {
        // Listening before each look, so a turn that ends after the look is still heard.
        let mut ended = self.inner.ended.subscribe();
        while !self.inner.lock().tasks.is_empty() {
            if ended.changed().await.is_err() {
                break;
            }
        }
    }

    pub fn is_running(&self, node_id: &str) -> bool {
        self.inner.lock().tasks.contains_key(node_id)
    }

    pub async fn wait(&self, chat_id: &str) -> Result<(), ChatError> {
        let mut ended = self.inner.ended.subscribe();
        while self.inner.lock().tasks.values().any(|(chat, _)| chat == chat_id) {
            if ended.changed().await.is_err() {
                break;
            }
        }
        Ok(())
    }

    pub fn subscribe(&self, chat_id: &str) -> Result<Subscription, ChatError> {
        // Listen first, then read: a change saved before the read is in the snapshot, and one
        // saved after it is published to this subscriber (a node is published after each save).
        let shared = Arc::new(Pending::default());
        self.inner.lock().subscribers.entry(chat_id.to_owned()).or_default().push(Arc::downgrade(&shared));
        let view = self.inner.read_view(chat_id)?; // on an error, `shared` drops and the entry with it
        let known = view.revision.clone();
        Ok(Subscription { snapshot: Some(ChatEvent::Chat(Box::new(view))), shared, chat: chat_id.to_owned(), service: Arc::downgrade(&self.inner), known, gone: false })
    }

    pub async fn export(&self, chat_id: &str, log_dir: &Path, judge: Option<Judge<'_>>, leaves: Option<&[String]>) -> Result<Exported, ChatError> {
        let id = chat_id.to_owned();
        let chat = self.inner.blocking(move |inner| inner.read(&id)).await?;
        if let Some(bad) = leaves.unwrap_or_default().iter().find(|l| !chat.nodes.contains_key(*l)) {
            return Err(ChatError::Refused(format!("leaves must be this chat's node ids; no node '{bad}'")));
        }
        let path = chat.environment.clone();
        let environment = self.inner.blocking(move |inner| inner.environment(&mut inner.lock(), &path)).await?;
        export_chat(&chat, &environment, log_dir, judge, leaves).await
    }
}

fn client_prompt_refusal(engine: &str, client_prompt: ClientPrompt, system: &str) -> Option<String> {
    if client_prompt.is_kept() {
        return None;
    }
    match Client::named(engine) {
        None => Some(format!("the {engine} engine has no system prompt but the chat's, so there is none to replace; replace a client's prompt on claude-code or codex")),
        Some(client) => client.cannot_replace_prompt(system).map(str::to_owned),
    }
}

fn dedup(items: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.clone()));
}

fn add_turn(chat: &mut Chat, user: &str, web: &str, reasoning: &Reasoning) -> Result<Node, ChatError> {
    let mut node = Node::new(Some(user.to_owned()), Role::Assistant);
    node.reasoning = reasoning.clone();
    node.web = Some(web.to_owned());
    node.engine = Some(chat.engine.clone());
    node.model = Some(chat.model.clone());
    node.status = Status::Running;
    Ok(chat.add(node)?.clone())
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the runtime's blocking threads: the store's lock can be held by another
    /// process for as long as it likes, and reading and writing a chat is file work.
    async fn blocking<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Inner) -> T + Send + 'static) -> T {
        let inner = self.clone();
        match tokio::task::spawn_blocking(move || f(&inner)).await {
            Ok(out) => out,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // Only when the runtime shuts down, which drops this task too.
            Err(e) => panic!("chat store work stopped: {e}"),
        }
    }

    fn check(&self, chat_id: &str, known: Option<&str>, shared: &Pending) -> bool {
        match self.store.revision(chat_id) {
            Err(ChatError::NotFound(_)) => {
                self.chat_gone(chat_id);
                shared.put_other(ChatEvent::Gone(chat_id.to_owned()));
                true
            }
            // Loading it tells every subscriber (this one too) about the other process's change.
            Ok(now) if Some(now.as_str()) != known && !self.saved_here(chat_id, &now) => {
                match self.read(chat_id) {
                    Ok(_) | Err(ChatError::NotFound(_)) => {} // gone: the next check says so
                    Err(e) => tracing::warn!("chat {chat_id}: {e}"),
                }
                false
            }
            _ => false,
        }
    }

    /// Call it under the store lock: a turn's end is saved before its mark goes.
    fn interrupt_orphans(&self, chat: &mut Chat) -> bool {
        let mut found = false;
        for node in chat.nodes.values_mut().filter(|n| n.status == Status::Running) {
            if !self.store.is_running(&node.id) {
                node.status = Status::Error;
                node.error = Some("interrupted: mirage stopped during this turn".into());
                found = true;
            }
        }
        found
    }

    /// Takes the store lock: never call it holding the state lock.
    fn read(&self, chat_id: &str) -> Result<Chat, ChatError> {
        let _lock = self.store.lock()?;
        self.load_locked(chat_id)
    }

    /// Loads the chat under the store lock. When the file isn't as this service last saved or
    /// read it (another process changed it), or a turn was just marked interrupted, subscribers
    /// get the whole chat again: this service's own saves only publish the nodes they change, so
    /// a save right after another process's would otherwise hide that process's nodes for good.
    fn load_locked(&self, chat_id: &str) -> Result<Chat, ChatError> {
        let before = self.store.revision(chat_id).ok();
        let known = self.saved.lock().unwrap_or_else(|e| e.into_inner()).get(chat_id).cloned();
        let mut chat = self.store.load(chat_id)?;
        let interrupted = self.interrupt_orphans(&mut chat);
        if interrupted {
            self.save(&mut chat)?;
        }
        let foreign = before.is_some() && before != known;
        if foreign
            && let Some(r) = &before
            && !interrupted
        {
            self.saved.lock().unwrap_or_else(|e| e.into_inner()).insert(chat_id.to_owned(), r.clone());
        }
        // A chat this service reads for the first time has no subscriber with an older copy.
        if interrupted || (foreign && known.is_some()) {
            let revision = self.store.revision(chat_id).ok();
            let mut state = self.lock();
            let prompt = self.environment(&mut state, &chat.environment).ok().map(|sc| sc.prompt.clone());
            self.publish_other(&mut state, chat_id, ChatEvent::Chat(Box::new(ChatView { chat: chat.clone(), prompt, revision })));
        }
        Ok(chat)
    }

    /// Call it under the store lock.
    fn save(&self, chat: &mut Chat) -> Result<Option<String>, ChatError> {
        self.store.save(chat)?;
        let revision = self.store.revision(&chat.id).ok();
        if let Some(r) = &revision {
            self.saved.lock().unwrap_or_else(|e| e.into_inner()).insert(chat.id.clone(), r.clone());
        }
        Ok(revision)
    }

    fn saved_here(&self, chat_id: &str, revision: &str) -> bool {
        self.saved.lock().unwrap_or_else(|e| e.into_inner()).get(chat_id).is_some_and(|r| r == revision)
    }

    /// Returns the store lock still held: publish what the save changed before letting it go, so
    /// subscribers hear of saves in the order they were made. A reload is queued under that lock
    /// ([`load_locked`](Self::load_locked)), so a node published after it was let go could land
    /// behind a reload newer than it and leave a subscriber on the older revision.
    /// Never call it holding the state lock.
    fn update<R>(&self, chat_id: &str, change: impl FnOnce(&mut Chat) -> Result<R, ChatError>) -> Result<(Chat, R, Option<String>, StoreLock), ChatError> {
        self.update_at(chat_id, None, change)
    }

    fn update_at<R>(&self, chat_id: &str, seen: Option<&str>, change: impl FnOnce(&mut Chat) -> Result<R, ChatError>) -> Result<(Chat, R, Option<String>, StoreLock), ChatError> {
        let lock = self.store.lock()?;
        if let Some(seen) = seen
            && self.store.revision(chat_id)? != seen
        {
            return Err(ChatError::Changed(chat_id.to_owned()));
        }
        let mut chat = self.load_locked(chat_id)?;
        let out = change(&mut chat)?;
        let revision = self.save(&mut chat)?;
        Ok((chat, out, revision, lock))
    }

    fn environment(&self, state: &mut State, path: &str) -> Result<Arc<Environment>, ChatError> {
        if let Some((sc, stamp)) = state.environments.get(path)
            && sc.stamp() == *stamp
        {
            return Ok(sc.clone());
        }
        let (sc, stamp) = mirage_core::load_stamped(path)?;
        let sc = Arc::new(sc);
        state.environments.insert(path.to_owned(), (sc.clone(), stamp));
        Ok(sc)
    }

    /// Takes the store lock: never call it holding the state lock.
    fn read_view(&self, chat_id: &str) -> Result<ChatView, ChatError> {
        let (chat, revision) = {
            let _lock = self.store.lock()?;
            let chat = self.load_locked(chat_id)?;
            (chat, self.store.revision(chat_id).ok())
        };
        let prompt = self.environment(&mut self.lock(), &chat.environment).ok().map(|sc| sc.prompt.clone());
        Ok(ChatView { chat, prompt, revision })
    }

    fn publish(&self, state: &mut State, chat_id: &str, node: Node, revision: Option<String>) {
        let Some(subs) = state.subscribers.get_mut(chat_id) else { return };
        subs.retain(|s| s.strong_count() > 0);
        let event = NodeEvent { chat: chat_id.to_owned(), node, at: now(), revision };
        for sub in subs.iter().filter_map(Weak::upgrade) {
            sub.put(event.clone());
        }
    }

    fn publish_other(&self, state: &mut State, chat_id: &str, event: ChatEvent) {
        let Some(subs) = state.subscribers.get_mut(chat_id) else { return };
        subs.retain(|s| s.strong_count() > 0);
        for sub in subs.iter().filter_map(Weak::upgrade) {
            sub.put_other(event.clone());
        }
    }

    fn chat_gone(&self, chat_id: &str) {
        for (chat, token) in self.lock().tasks.values() {
            if chat == chat_id {
                token.cancel();
            }
        }
    }

    fn update_turn(&self, chat_id: &str, node_id: &str, change: impl FnOnce(&mut Node)) -> Result<(), ChatError> {
        let changed = self.update(chat_id, |chat| {
            let node = chat.nodes.get_mut(node_id).ok_or_else(|| ChatError::NotFound(chat_id.into()))?;
            change(node);
            Ok(node.clone())
        });
        match changed {
            Ok((_, node, revision, _held)) => {
                self.publish(&mut self.lock(), chat_id, node, revision);
                Ok(())
            }
            Err(ChatError::NotFound(id)) => {
                self.chat_gone(chat_id);
                self.publish_other(&mut self.lock(), chat_id, ChatEvent::Gone(chat_id.to_owned()));
                Err(ChatError::NotFound(id))
            }
            Err(e) => {
                tracing::warn!("chat {chat_id}: {e}");
                Err(e)
            }
        }
    }

    /// Runs the turn `node_id`, holding its running mark until its end is saved.
    fn start(self: &Arc<Self>, state: &mut State, chat_id: &str, node_id: &str, running: RunningTurn) {
        let token = CancellationToken::new();
        state.tasks.insert(node_id.to_owned(), (chat_id.to_owned(), token.clone()));
        let (inner, chat_id, node_id) = (self.clone(), chat_id.to_owned(), node_id.to_owned());
        // Made here, outside the turn, so a turn that panics still has every message it added
        // saved before its end.
        let (added, queue) = mpsc::unbounded_channel();
        let saver = self.runtime.spawn(self.clone().save_messages(chat_id.clone(), node_id.clone(), queue));
        self.runtime.spawn(async move {
            // A panic in the engine (or the web under it) still ends the turn, so it never stays running.
            let run = AssertUnwindSafe(inner.run(&chat_id, &node_id, token, added)).catch_unwind().await;
            let ended = run.unwrap_or_else(|panic| {
                let why = panic.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
                tracing::error!("chat {chat_id} turn {node_id} panicked: {why}");
                Ended::early(format!("panic: {why}"))
            });
            // The turn's sender is gone with it, so this ends once the last message is saved.
            let unsaved = saver.await.unwrap_or_else(|e| {
                tracing::error!("chat {chat_id} turn {node_id}: saving its messages stopped: {e}");
                Vec::new()
            });
            let (c, n) = (chat_id.clone(), node_id.clone());
            if let Err(e) = tokio::task::spawn_blocking({
                let inner = inner.clone();
                move || inner.finish(&c, &n, ended, &unsaved)
            })
            .await
            {
                tracing::error!("chat {chat_id} turn {node_id}: saving its end stopped: {e}");
                inner.lock().tasks.remove(&node_id);
            }
            drop(running);
            inner.ended.send_modify(|n| *n += 1);
        });
    }

    /// Messages whose save failed (a full or briefly read-only disk) go with the next save, so the file never
    /// skips one; those still unsaved when the turn ends are returned, for its end to save.
    async fn save_messages(self: Arc<Self>, chat_id: String, node_id: String, mut queue: mpsc::UnboundedReceiver<Added>) -> Vec<Added> {
        let mut unsaved = Vec::new();
        while let Some(added) = queue.recv().await {
            unsaved.push(added);
            let (c, n, batch) = (chat_id.clone(), node_id.clone(), std::mem::take(&mut unsaved));
            unsaved = self
                .blocking(move |inner| match inner.update_turn(&c, &n, |node| add_messages(node, &batch)) {
                    // A deleted chat's turn is stopping: nothing of it is saved again.
                    Ok(()) | Err(ChatError::NotFound(_)) => Vec::new(),
                    Err(_) => batch,
                })
                .await;
        }
        unsaved
    }

    /// The turn's engine, where its calls come from, and what the turn is given.
    fn prepare(&self, chat_id: &str, node_id: &str) -> Result<Prepared, TurnError> {
        let gone = || TurnError::new("ChatError", format!("chat {chat_id} was deleted"));
        let chat = match self.read(chat_id) {
            Ok(chat) => chat,
            Err(ChatError::NotFound(_)) => return Err(gone()),
            Err(e) => return Err(TurnError::new("ChatError", e.to_string())),
        };
        let node = chat.nodes.get(node_id).ok_or_else(gone)?;
        let engine = self.engines.get(&chat.engine).cloned().ok_or_else(|| TurnError::new("ChatError", format!("no '{}' engine is available here", chat.engine)))?;
        let sc = self.environment(&mut self.lock(), &chat.environment).map_err(|e| TurnError::new("EnvironmentError", e.to_string()))?;
        let web = node.web.clone().unwrap_or_else(|| chat.web.clone());
        let variant = variant(&web).ok_or_else(|| TurnError::new("ChatError", format!("unknown web '{web}'")))?;
        let snapshot = Snapshot::new(self.snapshot_dir.join(sc.web_name()));
        let mut sc = (*sc).clone();
        sc.freeze();
        let sc = chat.engine_kind().dated(sc, today());
        let world = Arc::new(World::new(sc, variant, snapshot, self.live.clone()));
        // A finished turn: one that failed or was cut short left no state to build on.
        let before = chat.last_finished(node.parent.as_deref());
        let history = chat.history(node.parent.as_deref());
        let known = before.map_or(usize::from(!chat.system.is_empty()), |b| chat.history(Some(&b.id)).len());
        let ctx = TurnContext {
            chat_id: chat_id.to_owned(),
            node_id: node_id.to_owned(),
            environment: chat.environment.clone(),
            model: chat.model.clone(),
            system: chat.system.clone(),
            client_prompt: chat.client_prompt,
            profile: chat.profile.unwrap_or_default(),
            reasoning: node.reasoning.clone(),
            api: chat.api,
            route: chat.route.clone(),
            unseen: history.get(known..).unwrap_or_default().to_vec(),
            history,
            world,
            meta: before.map(|b| b.meta.clone()).unwrap_or_default(),
            max_model_calls: None,
        };
        let tools = if chat.on_a_client() { None } else { mirage_eval::tools_version(ctx.profile, &ctx.model, ctx.route.as_ref().and_then(crate::tree::ChatRoute::speaking)) };
        Ok(Prepared { engine, origin: chat.engine_kind().origin(), tools, ctx })
    }

    async fn until_deleted(self: &Arc<Self>, chat_id: &str) {
        loop {
            tokio::time::sleep(POLL).await;
            let id = chat_id.to_owned();
            if self.blocking(move |inner| matches!(inner.store.revision(&id), Err(ChatError::NotFound(_)))).await {
                return;
            }
        }
    }

    async fn run(self: &Arc<Self>, chat_id: &str, node_id: &str, cancel: CancellationToken, added: mpsc::UnboundedSender<Added>) -> Ended {
        let (c, n) = (chat_id.to_owned(), node_id.to_owned());
        let prepared = self.blocking(move |inner| inner.prepare(&c, &n)).await;
        match prepared {
            Err(e) => Ended::early(e.to_string()),
            Ok(Prepared { engine, origin, tools, ctx }) => {
                let digest = ctx.world.environment().digest();
                let level = match &ctx.route {
                    Some(route) => route.level(&ctx.model, &ctx.reasoning).map_err(|why| match route.fell_back() {
                        true => format!("{why}: this chat read its route when it was made, and a new chat reads it again"),
                        false => why,
                    }),
                    None => reasoning::level(&ctx.model, &ctx.reasoning, origin, engine.levels(&ctx.model)).await,
                };
                let level = match level {
                    Ok(level) => level,
                    Err(why) => return Ended::early(TurnError::new("ChatError", why).to_string()),
                };
                let world = ctx.world.clone();
                // Asked on both sides of the turn's calls, since the app's key can change under a turn,
                // and here rather than in the engine, so a turn that fails or is cancelled says too.
                let model = ctx.model.clone();
                let key = engine.key(&model);
                let on_message = |message: ChatMessage| {
                    let _ = added.send(Added { events: events(&world), digest: digest.clone(), message });
                };
                let outcome = tokio::select! {
                    turn = engine.turn(ctx, &on_message) => match turn {
                        Ok(turn) => Outcome::Done(turn),
                        Err(e) => {
                            tracing::warn!("chat {chat_id} turn {node_id} failed: {e}");
                            Outcome::Failed(e.to_string())
                        }
                    },
                    () = cancel.cancelled() => Outcome::Cancelled,
                    // Another process deleting the chat would otherwise be noticed only at the
                    // turn's next save, or by a subscriber, and a waiting model may not save again.
                    () = self.until_deleted(chat_id) => Outcome::Cancelled,
                };
                let keys = crate::export::keys_of([key, engine.key(&model)].into_iter().flatten().map(|(holder, source)| serde_json::json!({holder: source.to_json()})));
                Ended { outcome, world: Some(world), level, tools, keys: (!keys.is_empty()).then_some(Value::Object(keys)) }
            }
        }
    }

    /// The caller drops its running mark after this. An end that can't be saved still reaches subscribers, as
    /// `Gone` or [`ChatEvent::Unsaved`], so no one waits for a node that will never change again.
    fn finish(&self, chat_id: &str, node_id: &str, ended: Ended, unsaved: &[Added]) {
        let Ended { outcome, world, level, tools, keys } = ended;
        let saved = self.update_turn(chat_id, node_id, |node| {
            add_messages(node, unsaved);
            node.level = level;
            node.tools = tools.map(str::to_owned);
            match outcome {
                Outcome::Done(turn) => {
                    node.stop_reason = turn.stop_reason;
                    node.meta = turn.meta;
                    node.usage = turn.usage;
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
            if let Some(keys) = keys {
                node.meta.insert(crate::engines::KEYS.to_owned(), keys);
            }
            if let Some(world) = world.as_deref() {
                node.events = events(world);
                node.environment_digest = Some(world.environment().digest());
            }
        });
        let mut state = self.lock();
        state.tasks.remove(node_id);
        if let Err(e) = saved
            && !matches!(e, ChatError::NotFound(_))
        {
            let event = UnsavedTurn { chat: chat_id.to_owned(), node: node_id.to_owned(), error: format!("the turn ended but couldn't be saved: {e}") };
            self.publish_other(&mut state, chat_id, ChatEvent::Unsaved(Box::new(event)));
        }
    }
}

fn add_messages(node: &mut Node, added: &[Added]) {
    node.messages.extend(added.iter().map(|a| dump_message(&a.message)));
    if let Some(last) = added.last() {
        node.events = last.events.clone();
        node.environment_digest = Some(last.digest.clone());
    }
}

fn events(world: &World) -> Vec<Value> {
    world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect()
}
