//! A chat as a tree of turns, stored as a flat map of nodes.
//! One JSON file per chat, with messages as Inspect's `model_dump` gives them, so a chat loaded and saved
//! unchanged keeps its bytes.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use mirage_inspect::{ChatMessage, ModelUsage};
use mirage_model::Reasoning;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ChatError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    #[default]
    Done,
    /// Failed, cancelled or interrupted; `error` says which.
    Error,
}

/// Seconds since the epoch.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or_default()
}

/// A new node or chat id: eight hex digits.
pub fn new_id() -> String {
    hex::encode(rand::random::<[u8; 4]>())
}

/// One node of the tree. Field order is the file's, as every saved chat has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    pub role: Role,
    /// Inspect `ChatMessage` dumps, as [`dump_message`] writes them.
    #[serde(default)]
    pub messages: Vec<Value>,
    #[serde(default)]
    pub web: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    /// The turn's web log, as `WebEvent`s serialize.
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub meta: Map<String, Value>,
    /// The reasoning level asked of an assistant turn.
    #[serde(default, skip_serializing_if = "Reasoning::is_default")]
    pub reasoning: Reasoning,
    /// What it resolved to on the turn's route, where known: the level asked, or the route's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// The version of the tools an assistant turn gave its model ([`mirage_eval::tools_version`]), where they have
    /// one: a chat's turns can be made by different mirages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    /// The [`digest`](mirage_core::Environment::digest) of the environment as an assistant turn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_digest: Option<String>,
    /// The tokens an assistant turn's calls used, by Inspect model name, where its engine said.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub usage: IndexMap<String, ModelUsage>,
    #[serde(default)]
    pub children: Vec<String>,
    #[serde(default = "now")]
    pub created: f64,
    /// Fields this version doesn't know, kept so a newer version's file survives a save.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Node {
    pub fn user(parent: Option<String>, text: &str) -> Node {
        Node { messages: vec![dump_message(&ChatMessage::user(text))], ..Node::new(parent, Role::User) }
    }

    pub fn new(parent: Option<String>, role: Role) -> Node {
        Node {
            id: new_id(),
            parent,
            role,
            messages: Vec::new(),
            web: None,
            engine: None,
            model: None,
            status: Status::Done,
            error: None,
            stop_reason: None,
            events: Vec::new(),
            meta: Map::new(),
            reasoning: Reasoning::Default,
            level: None,
            tools: None,
            environment_digest: None,
            usage: IndexMap::new(),
            children: Vec::new(),
            created: now(),
            extra: Map::new(),
        }
    }

    /// The node's messages as Inspect messages (each was checked when the chat loaded).
    pub fn chat_messages(&self) -> Vec<ChatMessage> {
        self.messages.iter().filter_map(|m| load_message(m).ok()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    pub environment: String,
    pub model: String,
    pub engine: String,
    pub system: String,
    #[serde(default, skip_serializing_if = "ClientPrompt::is_kept")]
    pub client_prompt: ClientPrompt,
    /// The web tools every turn of a chat on the API gets, settled when it is made. None for a client's chat,
    /// whose model gets the client's own tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<mirage_model::Profile>,
    /// The API every turn speaks to the chat's endpoint in: the one its route was read in, else the one named
    /// for it. None for a model on its provider's API, and for an endpoint's first API where no route was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<mirage_model::Api>,
    /// What a chat on an endpoint read of its route when it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ChatRoute>,
    /// The title; empty means the first message stands in.
    #[serde(default)]
    pub title: String,
    /// The web a turn runs on before any fork.
    #[serde(default = "tampered")]
    pub web: String,
    #[serde(default)]
    pub nodes: IndexMap<String, Node>,
    #[serde(default = "now")]
    pub created: f64,
    #[serde(default = "now")]
    pub updated: f64,
    /// Fields this version doesn't know, kept so a newer version's file survives a save.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An endpoint model's route as a chat read and probed it once, when it was made: every turn's request is built
/// on it, and an export records it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRoute {
    #[serde(flatten)]
    pub route: mirage_model::Route,
    /// Whether the chat's requests carry its model's maker's settings: where the route took them.
    pub makers: bool,
    /// What the probe answered, as a run's log records one.
    pub probe: Value,
}

impl ChatRoute {
    pub fn of(probed: &mirage_eval::probe::Probed) -> ChatRoute {
        ChatRoute { route: probed.route.clone(), makers: probed.makers, probe: probed.probe.value() }
    }

    /// The route a turn's request is built for ([`mirage_model::Request::for_route`]): None where it is the
    /// plain endpoint's.
    pub fn speaking(&self) -> Option<&mirage_model::Route> {
        self.makers.then_some(&self.route)
    }

    /// Whether the route refused the model's maker's settings when the chat was made, so its turns send the
    /// endpoint's plain request.
    pub fn fell_back(&self) -> bool {
        !self.makers && self.route.makers().is_some()
    }

    /// The levels a turn can ask for, as a run's model has them over its route: none where the route refused
    /// its maker's settings, since a run asked for a level there fails at its probe and the chat's asked for none.
    pub fn levels(&self) -> Option<mirage_model::Levels> {
        if self.fell_back() {
            return None;
        }
        let maker = self.speaking().and_then(mirage_model::Route::makers).map(|identity| identity.name());
        mirage_model::reasoning::over_route(self.route.levels.clone(), maker.as_deref())
    }

    /// The level `asked` gives a turn of `model` on this route.
    pub fn level(&self, model: &str, asked: &mirage_model::Reasoning) -> Result<Option<String>, String> {
        if self.fell_back() && !asked.is_default() {
            return Err(format!("{} refused {model}'s maker's settings when this chat was made, so its turns run at default: a new chat reads the route again", self.route.host));
        }
        mirage_model::reasoning::resolve_level(model, self.levels().as_ref(), asked)
    }

    /// Why the route refused the model's maker's settings when the chat was made, where it did.
    pub fn refused(&self) -> Option<&str> {
        self.probe.get("refused")?.as_str()
    }

    pub fn provenance(&self) -> Value {
        mirage_eval::probe::provenance(&self.route, self.makers, &self.probe)
    }
}

/// Whose system prompt a turn through Claude Code or Codex reads: the client's own with the chat's added, or the
/// chat's in its place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientPrompt {
    #[default]
    Keep,
    Replace,
}

impl ClientPrompt {
    pub const ALL: [ClientPrompt; 2] = [ClientPrompt::Keep, ClientPrompt::Replace];

    /// Its name in a chat file, an export and `mirage chat new --client-prompt`.
    pub fn as_str(self) -> &'static str {
        match self {
            ClientPrompt::Keep => "keep",
            ClientPrompt::Replace => "replace",
        }
    }

    pub fn parse(name: &str) -> Option<ClientPrompt> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }

    pub fn is_kept(&self) -> bool {
        *self == ClientPrompt::Keep
    }
}

fn tampered() -> String {
    "tampered".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSummary {
    pub id: String,
    /// The title, else the first 80 characters of the first message.
    pub title: String,
    pub environment: String,
    pub model: String,
    pub engine: String,
    #[serde(rename = "nodes")]
    pub node_count: usize,
    pub running: usize,
    pub created: f64,
    pub updated: f64,
}

impl Chat {
    /// The local day the chat was made.
    pub fn made_on(&self) -> chrono::NaiveDate {
        chrono::DateTime::from_timestamp(self.created as i64, 0).map_or_else(mirage_core::library::today, |t| t.with_timezone(&chrono::Local).date_naive())
    }

    /// The engine its turns run on: a client's, else the API's (`direct`).
    pub fn engine_kind(&self) -> mirage_eval::JudgeEngine {
        crate::client::Client::engine_named(&self.engine)
    }

    pub fn on_a_client(&self) -> bool {
        self.engine_kind() != mirage_eval::JudgeEngine::Api
    }

    /// The date the chat's turns read `environment` as of when it was made.
    pub fn dated(&self, environment: &mirage_core::Environment) -> chrono::NaiveDate {
        self.engine_kind().dated(environment.clone(), self.made_on()).now
    }

    /// Whether `system` is `environment`'s own prompt, as it was dated when the chat was made.
    pub fn system_is_environments(&self, environment: &mirage_core::Environment) -> bool {
        self.system == self.engine_kind().dated(environment.clone(), self.made_on()).system_prompt()
    }

    pub fn new(environment: impl Into<String>, model: impl Into<String>, engine: impl Into<String>, system: impl Into<String>) -> Chat {
        let created = now();
        Chat {
            id: new_id(),
            environment: environment.into(),
            model: model.into(),
            engine: engine.into(),
            system: system.into(),
            client_prompt: ClientPrompt::Keep,
            profile: None,
            api: None,
            route: None,
            title: String::new(),
            web: tampered(),
            nodes: IndexMap::new(),
            created,
            updated: created,
            extra: Map::new(),
        }
    }

    pub fn add(&mut self, node: Node) -> Result<&Node, ChatError> {
        if let Some(parent) = &node.parent {
            let Some(p) = self.nodes.get_mut(parent) else { return Err(ChatError::Refused(format!("no node '{parent}' in chat {}", self.id))) };
            p.children.push(node.id.clone());
        }
        let id = node.id.clone();
        self.nodes.insert(id.clone(), node);
        Ok(&self.nodes[&id])
    }

    pub fn path(&self, node_id: Option<&str>) -> Vec<&Node> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut at = node_id;
        while let Some(id) = at {
            // A file with a cycle (hand-edited) ends the walk rather than looping.
            let Some(node) = self.nodes.get(id).filter(|_| seen.insert(id)) else { break };
            out.push(node);
            at = node.parent.as_deref();
        }
        out.reverse();
        out
    }

    /// Each turn counts up to its last tool call that got all its results: one cut short, or stopped by a loop
    /// limit, can end with calls nobody answered.
    pub fn history(&self, node_id: Option<&str>) -> Vec<ChatMessage> {
        let mut messages = Vec::new();
        if !self.system.is_empty() {
            messages.push(ChatMessage::system(self.system.clone()));
        }
        for node in self.path(node_id) {
            messages.extend(answered(node.chat_messages()));
        }
        messages
    }

    pub fn branch_web(&self, node_id: Option<&str>) -> String {
        self.path(node_id).iter().rev().find_map(|n| n.web.clone().filter(|w| !w.is_empty())).unwrap_or_else(|| self.web.clone())
    }

    pub fn roots(&self) -> Vec<&Node> {
        self.nodes.values().filter(|n| n.parent.is_none()).collect()
    }

    pub fn leaves(&self) -> Vec<&Node> {
        self.nodes.values().filter(|n| n.children.is_empty()).collect()
    }

    pub fn last_finished(&self, node_id: Option<&str>) -> Option<&Node> {
        self.path(node_id).into_iter().rev().find(|n| n.role == Role::Assistant && n.status == Status::Done)
    }

    pub fn summary(&self) -> ChatSummary {
        let mut roots = self.roots();
        roots.sort_by(|a, b| a.created.total_cmp(&b.created));
        let prompt = roots.iter().find(|n| !n.messages.is_empty()).and_then(|n| load_message(&n.messages[0]).ok()).map(|m| m.text()).unwrap_or_default();
        ChatSummary {
            id: self.id.clone(),
            title: if self.title.is_empty() { prompt.chars().take(80).collect() } else { self.title.clone() },
            environment: self.environment.clone(),
            model: self.model.clone(),
            engine: self.engine.clone(),
            node_count: self.nodes.len(),
            running: self.nodes.values().filter(|n| n.status == Status::Running).count(),
            created: self.created,
            updated: self.updated,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("a chat serializes")
    }

    pub fn to_json_text(&self) -> String {
        serde_json::to_string(self).expect("a chat serializes")
    }

    pub fn from_json_text(text: &str) -> Result<Chat, String> {
        let chat: Chat = serde_json::from_str(text).map_err(|e| e.to_string())?;
        for node in chat.nodes.values() {
            for m in &node.messages {
                load_message(m).map_err(|e| format!("node {}: {e}", node.id))?;
            }
        }
        Ok(chat)
    }
}

/// A turn cut short (cancelled, failed) up to its last tool call that got all its results.
///
/// The API refuses a history with a tool call and no result, so a later turn can't build on one.
pub fn answered(turn: Vec<ChatMessage>) -> Vec<ChatMessage> {
    for i in (0..turn.len()).rev() {
        if let ChatMessage::Assistant(m) = &turn[i]
            && let Some(calls) = m.tool_calls.as_ref().filter(|c| !c.is_empty())
        {
            let results: HashSet<&str> = turn[i + 1..]
                .iter()
                .filter_map(|r| match r {
                    ChatMessage::Tool(t) => t.tool_call_id.as_deref(),
                    _ => None,
                })
                .collect();
            if !calls.iter().all(|c| results.contains(c.id.as_str())) {
                let mut turn = turn;
                turn.truncate(i);
                return turn;
            }
            break;
        }
    }
    turn
}

/// The keys every Inspect message starts with, before `role` (pydantic's field order).
const BASE_KEYS: [&str; 4] = ["id", "content", "source", "metadata"];

/// A message as Inspect's `model_dump(mode="json", exclude_none=True)` writes it: unset fields
/// left out, keys in pydantic's order (`role` after the base fields, not first).
pub fn dump_message(message: &ChatMessage) -> Value {
    let Value::Object(mut map) = serde_json::to_value(message).expect("a message serializes") else { unreachable!("a message is an object") };
    let mut out = Map::new();
    for key in BASE_KEYS {
        if let Some(v) = map.shift_remove(key) {
            out.insert(key.into(), v);
        }
    }
    if let Some(role) = map.shift_remove("role") {
        out.insert("role".into(), role);
    }
    out.extend(map);
    Value::Object(out)
}

pub fn load_message(data: &Value) -> Result<ChatMessage, serde_json::Error> {
    ChatMessage::deserialize(data)
}

#[derive(Debug, Clone)]
pub struct ChatStore {
    root: PathBuf,
}

pub struct StoreLock {
    _file: std::fs::File,
}

/// A turn marked running (see [`ChatStore::mark_running`]). Drop it once the turn's end is saved.
pub struct RunningTurn {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        // The turn's end is already in the chat file, so a reader that still opens this path
        // and gets the lock finds the turn finished, not interrupted.
        let _ = std::fs::remove_file(&self.path);
        self.file.take();
    }
}

impl ChatStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        ChatStore { root: root.into() }
    }

    pub fn in_home(home: &Path) -> Self {
        Self::new(home.join("chats"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file for `chat_id`. Ids are ours (lowercase hex); anything else must not reach the
    /// filesystem, so it is refused as an unknown chat.
    pub fn path(&self, chat_id: &str) -> Result<PathBuf, ChatError> {
        if chat_id.is_empty() || !chat_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(ChatError::NotFound(chat_id.into()));
        }
        Ok(self.root.join(format!("{chat_id}.json")))
    }

    /// Saves `chat`, stamping `updated`. The file is replaced whole, so a reader never sees half of it.
    pub fn save(&self, chat: &mut Chat) -> Result<(), ChatError> {
        chat.updated = now();
        self.write(chat)
    }

    pub fn write(&self, chat: &Chat) -> Result<(), ChatError> {
        let path = self.path(&chat.id)?;
        let io = |source: io::Error| ChatError::Io { path: path.clone(), source };
        std::fs::create_dir_all(&self.root).map_err(io)?;
        mirage_core::os::write_atomic(&path, chat.to_json_text().as_bytes()).map_err(io)
    }

    pub fn load(&self, chat_id: &str) -> Result<Chat, ChatError> {
        let path = self.path(chat_id)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ChatError::NotFound(chat_id.into())),
            Err(source) => return Err(ChatError::Io { path, source }),
        };
        Chat::from_json_text(&text).map_err(|reason| ChatError::Unreadable { id: chat_id.into(), reason })
    }

    /// Changes with every save by any process, so a reader holding an older copy can tell. Cheap: the file's
    /// metadata, not its contents.
    pub fn revision(&self, chat_id: &str) -> Result<String, ChatError> {
        let path = self.path(chat_id)?;
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ChatError::NotFound(chat_id.into())),
            Err(source) => return Err(ChatError::Io { path, source }),
        };
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        #[cfg(unix)]
        let file = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let file = 0u64;
        Ok(format!("{}-{modified}-{file}", meta.len()))
    }

    pub fn delete(&self, chat_id: &str) -> Result<(), ChatError> {
        let path = self.path(chat_id)?;
        std::fs::remove_file(&path).map_err(|e| if e.kind() == io::ErrorKind::NotFound { ChatError::NotFound(chat_id.into()) } else { ChatError::Io { path, source: e } })
    }

    /// The store's write lock, held until the guard drops. Every process that changes a chat (the
    /// app, each `mirage chat` command) loads it, changes it and saves it under this lock, so no
    /// one writes back a copy older than the file.
    pub fn lock(&self) -> Result<StoreLock, ChatError> {
        let file = self.lock_file(&self.root.join(".lock"))?;
        file.lock().map_err(|source| ChatError::Io { path: self.root.join(".lock"), source })?;
        Ok(StoreLock { _file: file })
    }

    /// Marks the turn `node_id` as running in this process until the guard drops. The OS drops
    /// the lock when a process dies, so [`is_running`](Self::is_running) tells a live turn from
    /// one a stopped process left behind.
    pub fn mark_running(&self, node_id: &str) -> Result<RunningTurn, ChatError> {
        let path = self.running_path(node_id)?;
        let file = self.lock_file(&path)?;
        file.lock().map_err(|source| ChatError::Io { path: path.clone(), source })?;
        Ok(RunningTurn { file: Some(file), path })
    }

    pub fn is_running(&self, node_id: &str) -> bool {
        let Ok(path) = self.running_path(node_id) else { return false };
        let Ok(file) = std::fs::File::open(&path) else { return false };
        matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    }

    fn running_path(&self, node_id: &str) -> Result<PathBuf, ChatError> {
        if node_id.is_empty() || !node_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(ChatError::Refused(format!("bad node id '{node_id}'")));
        }
        Ok(self.root.join(".running").join(format!("{node_id}.lock")))
    }

    fn lock_file(&self, path: &Path) -> Result<std::fs::File, ChatError> {
        let io = |source: io::Error| ChatError::Io { path: path.to_owned(), source };
        std::fs::create_dir_all(path.parent().expect("lock files are in a folder")).map_err(io)?;
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(io)
    }

    pub fn all(&self) -> Vec<Chat> {
        self.ids().iter().filter_map(|id| self.load(id).ok()).collect()
    }

    pub fn ids(&self) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.root) else { return Vec::new() };
        dir.filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?;
                self.path(id).is_ok().then(|| id.to_owned())
            })
            .collect()
    }
}
