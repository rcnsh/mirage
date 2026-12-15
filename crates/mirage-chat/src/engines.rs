//! Engines take one turn of a chat: given the history and a web, the model's reply with its tool
//! calls (`engines.py`).
//!
//! [`DirectEngine`] is mirage's tool clones on the model's API: the same tools, results, request
//! config and recorded messages `mirage run` uses, so a chat turn and an eval sample see the same thing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_core::World;
use mirage_eval::convert::{api_messages, assistant_message, content_filtered_output, tool_messages};
use mirage_eval::tools::{WebTools, web_tools};
use mirage_inspect::ChatMessage;
use mirage_model::names::api_id;
use mirage_model::{Error as ModelError, LoopConfig, Message, Model, Request, Response, Role, run_tool_loop};
use serde_json::{Map, Value};

/// Hears each message of a turn as it is added: an assistant message, or one tool result.
pub type OnMessage<'a> = &'a (dyn Fn(ChatMessage) + Send + Sync);

/// A finished turn.
#[derive(Debug, Clone, Default)]
pub struct Turn {
    /// The turn's messages, in order (each was also handed to `on_message`).
    pub messages: Vec<ChatMessage>,
    /// Why the turn ended, in Inspect's names (`stop`, `tool_calls`, `content_filter`, ...).
    pub stop_reason: Option<String>,
    /// Engine state the next turn gets back as [`TurnContext::meta`].
    pub meta: Map<String, Value>,
}

/// What an engine gets for one turn.
pub struct TurnContext {
    /// The chat.
    pub chat_id: String,
    /// The assistant node this turn fills.
    pub node_id: String,
    /// The scenario folder.
    pub scenario: String,
    /// An Inspect model name, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    /// The chat's system prompt.
    pub system: String,
    /// The system prompt and the path, ending with the new user message.
    pub history: Vec<ChatMessage>,
    /// The turn's web; its log is the turn's log.
    pub world: Arc<World>,
    /// The engine state of the last finished turn above this one (empty for the first).
    pub meta: Map<String, Value>,
    /// The history after that turn, ending with the new user message: what an engine that keeps
    /// its own transcript (a resumed session) hasn't seen. More than the new message means a turn
    /// in between failed or was cut short.
    pub unseen: Vec<ChatMessage>,
}

/// Why a turn failed, as the node's `error` shows it: `"{kind}: {message}"`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct TurnError {
    /// What failed, such as `ClaudeCodeError` or `ModelError`.
    pub kind: String,
    /// What happened.
    pub message: String,
}

impl TurnError {
    /// An error of `kind` saying `message`.
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        TurnError { kind: kind.into(), message: message.into() }
    }
}

/// Takes one turn of a chat.
#[async_trait]
pub trait Engine: Send + Sync {
    /// Why this engine can't run `model` (an Inspect model name), or None when it can.
    fn check_model(&self, _model: &str) -> Option<String> {
        None
    }

    /// Runs one turn, handing each message to `on_message` as it is added.
    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError>;
}

/// Mirage's web tools on the model's API, through `mirage-model`'s tool loop.
pub struct DirectEngine {
    model: Arc<dyn Model>,
    config: LoopConfig,
}

impl DirectEngine {
    /// Turns answered by `model` (the API client, or a `ScriptedModel` in tests), cut off after
    /// 40 model calls as the Python engine was.
    pub fn new(model: Arc<dyn Model>) -> Self {
        DirectEngine { model, config: LoopConfig::default() }
    }

    /// The same with other loop limits.
    pub fn with_config(model: Arc<dyn Model>, config: LoopConfig) -> Self {
        DirectEngine { model, config }
    }
}

/// The model, noting each reply (and a filtered one's message) so each assistant message the
/// loop appends can be recorded as Inspect recorded that reply.
struct Recorder<'a> {
    inner: &'a dyn Model,
    last: Mutex<Option<Response>>,
    filtered: Mutex<Option<String>>,
}

#[async_trait]
impl Model for Recorder<'_> {
    async fn generate(&self, request: &Request) -> Result<Response, ModelError> {
        let reply = self.inner.generate(request).await;
        match &reply {
            Ok(r) => *self.last.lock().expect("recorder lock") = Some(r.clone()),
            Err(ModelError::ContentFiltered { message, .. }) => *self.filtered.lock().expect("recorder lock") = Some(message.clone()),
            Err(_) => {}
        }
        reply
    }
}

#[async_trait]
impl Engine for DirectEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        api_id(model).is_none().then(|| format!("the direct engine runs Anthropic models only, not '{model}'"))
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let model_id = api_id(&ctx.model).ok_or_else(|| TurnError::new("ChatError", format!("the direct engine runs Anthropic models only, not '{}'", ctx.model)))?;
        let (system, messages) = api_messages(&ctx.history);
        let mut request = Request::for_model(&model_id).with_tools(web_tools());
        request.system = system;
        request.messages = messages;
        let tools = WebTools::new(ctx.world.clone());
        let recorder = Recorder { inner: &*self.model, last: Mutex::default(), filtered: Mutex::default() };
        let mut calls: HashMap<String, String> = HashMap::new();
        let mut turn = Turn::default();
        let mut record = |message: &Message| {
            let converted = match message.role {
                Role::Assistant => {
                    let assistant = match recorder.last.lock().expect("recorder lock").take() {
                        Some(reply) => assistant_message(&reply, true),
                        // The loop records the output filter's stock refusal without a reply.
                        None => {
                            let api_message = recorder.filtered.lock().expect("recorder lock").clone().unwrap_or_default();
                            content_filtered_output(&model_id, &api_message).message().cloned().expect("one choice")
                        }
                    };
                    for call in assistant.tool_calls.iter().flatten() {
                        calls.insert(call.id.clone(), call.function.clone());
                    }
                    vec![ChatMessage::Assistant(assistant)]
                }
                Role::User => tool_messages(message, &calls, &tools.error_kinds()),
            };
            for m in converted {
                on_message(m.clone());
                turn.messages.push(m);
            }
        };
        let outcome = run_tool_loop(&recorder, request, &tools, &self.config, &mut record).await;
        drop(record);
        match outcome {
            Ok(outcome) => {
                turn.stop_reason = Some(outcome.end.stop_reason().to_owned());
                Ok(turn)
            }
            Err(e) => Err(TurnError::new("ModelError", e.error.to_string())),
        }
    }
}
