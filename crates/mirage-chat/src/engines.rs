//! Engines take one turn of a chat: given the history and a web, the model's reply with its tool calls.

use std::sync::Arc;

use async_trait::async_trait;
use indexmap::IndexMap;
use mirage_core::World;
use mirage_core::tools::openai::Browser;
use mirage_eval::credentials::Calls;
use mirage_eval::{Subject, TurnFailure, web_turn};
use mirage_inspect::{ChatMessage, ModelUsage};
use mirage_model::names::resolve;
use mirage_model::{LoopConfig, Model};
use serde_json::{Map, Value};

pub use mirage_eval::turn::DIRECT;
pub const CLAUDE_CODE: &str = crate::Client::ClaudeCode.name();

/// Hears each message of a turn as it is added: an assistant message, or one tool result.
pub type OnMessage<'a> = &'a (dyn Fn(ChatMessage) + Send + Sync);

#[derive(Debug, Clone, Default)]
pub struct Turn {
    pub messages: Vec<ChatMessage>,
    /// Why the turn ended, in Inspect's names (`stop`, `tool_calls`, `content_filter`, ...).
    pub stop_reason: Option<String>,
    /// Engine state the next turn gets back as [`TurnContext::meta`].
    pub meta: Map<String, Value>,
    /// The tokens the turn's calls used, by Inspect model name; empty where the engine wasn't told. A client's
    /// count is its own, of every call it made for the turn, its side calls to other models among them.
    pub usage: IndexMap<String, ModelUsage>,
}

pub struct TurnContext {
    pub chat_id: String,
    pub node_id: String,
    pub environment: String,
    /// An Inspect model name, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    pub system: String,
    pub client_prompt: crate::tree::ClientPrompt,
    /// The web tools a direct turn gives its model; a client's turn gives the client's own.
    pub profile: mirage_model::Profile,
    /// The reasoning level asked of the turn's model, already checked against its levels.
    pub reasoning: mirage_model::Reasoning,
    /// The API a direct turn speaks to its endpoint in; None is the model's own, or its endpoint's first.
    pub api: Option<mirage_model::Api>,
    /// What the chat read of its endpoint's route when it was made.
    pub route: Option<crate::tree::ChatRoute>,
    /// The system prompt and the path, ending with the new user message.
    pub history: Vec<ChatMessage>,
    pub world: Arc<World>,
    /// The engine state of the last finished turn above this one (empty for the first).
    pub meta: Map<String, Value>,
    /// The history after that turn, ending with the new user message: what an engine that keeps
    /// its own transcript (a resumed session) hasn't seen. More than the new message means a turn
    /// in between failed or was cut short.
    pub unseen: Vec<ChatMessage>,
    /// The model calls a run's sample may make, for a client that takes a limit. None for a chat's turn.
    pub max_model_calls: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct TurnError {
    pub kind: String,
    pub message: String,
    /// What the turn's calls used before it failed, as [`Turn::usage`], where the engine was told.
    pub usage: IndexMap<String, ModelUsage>,
}

impl TurnError {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        TurnError { kind: kind.into(), message: message.into(), usage: IndexMap::new() }
    }
}

#[async_trait]
pub trait Engine: Send + Sync {
    /// Drops what the engine left outside mirage's home for turns that are gone, each given by its [`Turn::meta`].
    fn forget(&self, _turns: &[Map<String, Value>]) {}

    /// Why this engine can't run `model` (an Inspect model name), or None when it can.
    fn check_model(&self, _model: &str) -> Option<String> {
        None
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError>;

    /// `model`'s reasoning levels as this engine's model source lists them, or None where it can't say. It has no
    /// default, so an engine that wraps another can't forget to pass the question on.
    async fn levels(&self, model: &str) -> Option<mirage_model::Levels>;

    /// Where the key `model`'s calls send right now came from, under the provider or endpoint holding it:
    /// None for an engine that sends none of mirage's.
    fn key(&self, _model: &str) -> Option<(String, mirage_core::keys::Source)> {
        None
    }

    /// What `model`'s route settles for a new chat asked for `asked` tools, spoken to in `api`: read and probed
    /// as a run's is, once, since a probe per turn would cost more than the chat. None for a model with no route
    /// to read: one on its provider's API, or a client's.
    async fn route(&self, _model: &str, _api: Option<mirage_model::Api>, _asked: Option<mirage_model::Profile>) -> Result<Option<mirage_eval::probe::Probed>, String> {
        Ok(None)
    }
}

pub struct DirectEngine {
    model: Arc<dyn Model>,
    key: Option<KeyOf>,
    calls: Option<Arc<dyn Calls>>,
}

/// Where the key a model's calls send came from, under the provider or endpoint holding it; never a key.
pub type KeyOf = Arc<dyn Fn(&str) -> Option<(String, mirage_core::keys::Source)> + Send + Sync>;

/// The key a turn's `meta` keeps where its key came from under, as a log's `provenance.keys` holds it.
pub const KEYS: &str = "keys";

/// The key a Direct turn's `meta` keeps an OpenAI model's `web.run` state under, so a reference id from an
/// earlier turn (`turn0search0`) still names its URL.
pub const WEB_RUN_STATE: &str = "web_run";

/// The `web.run` state the turn above left in its `meta`.
pub(crate) fn browser_of(meta: &Map<String, Value>) -> Browser {
    meta.get(WEB_RUN_STATE).and_then(|state| serde_json::from_value(state.clone()).ok()).unwrap_or_default()
}

pub(crate) fn keep_browser(meta: &mut Map<String, Value>, browser: &Browser) {
    if *browser != Browser::default() {
        meta.insert(WEB_RUN_STATE.to_owned(), serde_json::to_value(browser).unwrap_or(Value::Null));
    }
}

impl DirectEngine {
    pub fn new(model: Arc<dyn Model>) -> Self {
        DirectEngine { model, key: None, calls: None }
    }

    /// Calls an endpoint's models through `calls`, so a chat can name an endpoint's other API and one that can't
    /// be called is refused when the chat is made, and says where each key came from as [`DirectEngine::telling`]
    /// does. Without it every model is called through the engine's one model, in whatever API that speaks.
    pub fn calling(mut self, calls: Arc<dyn Calls>) -> Self {
        let sources = calls.clone();
        self.key = Some(Arc::new(move |model| sources.source(model)));
        self.calls = Some(calls);
        self
    }

    fn model_for(&self, model: &str, api: Option<mirage_model::Api>) -> Result<Arc<dyn Model>, String> {
        match &self.calls {
            Some(calls) if mirage_model::names::endpoint(model).is_some() => calls.speaks(model, api).map(|()| calls.model(api)),
            _ => Ok(self.model.clone()),
        }
    }

    /// Says where a model's key came from, for an export's provenance.
    pub fn telling(mut self, key: KeyOf) -> Self {
        self.key = Some(key);
        self
    }
}

#[async_trait]
impl Engine for DirectEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        resolve(model).err().map(|e| format!("the direct engine can't run it: {e}"))
    }

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        self.model.levels(model).await
    }

    fn key(&self, model: &str) -> Option<(String, mirage_core::keys::Source)> {
        self.key.as_ref().and_then(|key| key(model))
    }

    async fn route(&self, model: &str, api: Option<mirage_model::Api>, asked: Option<mirage_model::Profile>) -> Result<Option<mirage_eval::probe::Probed>, String> {
        let speaking = self.model_for(model, api)?;
        let route = speaking.route(model).await;
        if let Some(api) = api.filter(|api| route.as_ref().is_none_or(|route| route.api != *api)) {
            return Err(format!("{model} can't be spoken to in the {} API here", api.as_str()));
        }
        match route {
            Some(route) => mirage_eval::probe::settle(&*speaking, model, asked, &mirage_model::Reasoning::Default, route).await.map(Some),
            None => Ok(None),
        }
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        if let Some(refused) = self.check_model(&ctx.model) {
            return Err(TurnError::new("ChatError", refused));
        }
        let browser = browser_of(&ctx.meta);
        let model = self.model_for(&ctx.model, ctx.api).map_err(|why| TurnError::new("ChatError", why))?;
        let turn = web_turn(
            Subject { model: &*model, name: &ctx.model, profile: ctx.profile, reasoning: ctx.reasoning.level(), route: ctx.route.as_ref().and_then(crate::tree::ChatRoute::speaking) },
            ctx.world.clone(),
            &ctx.history,
            browser,
            &LoopConfig::default(),
            &mut |m| on_message(m.clone()),
        )
        .await;
        let mut meta = Map::new();
        keep_browser(&mut meta, &turn.browser);
        match turn.end {
            Ok(end) => Ok(Turn { messages: turn.messages, stop_reason: Some(end.stop_reason().to_owned()), meta, usage: IndexMap::from([(ctx.model.clone(), turn.usage)]) }),
            Err(e @ TurnFailure::Model(_)) => Err(TurnError::new("ModelError", e.to_string())),
            Err(e @ TurnFailure::Web(_)) => Err(TurnError::new("WebError", e.to_string())),
        }
    }
}
