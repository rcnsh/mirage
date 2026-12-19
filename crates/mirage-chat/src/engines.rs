//! Engines take one turn of a chat: given the history and a web, the model's reply with its tool
//! calls.
//!
//! [`DirectEngine`] is mirage's tool clones on the model's API: the same tools, results, request
//! config and recorded messages `mirage run` uses, so a chat turn and an eval sample see the same thing.
//! It runs any model mirage has a client for (`mirage_model::names::resolve`), on whichever of them the
//! model it is given holds, each with its provider's tools: Claude's `web_search` and `web_fetch`, or
//! `web.run` for an OpenAI model, whose state between turns it keeps in the turn's `meta`
//! ([`WEB_RUN_STATE`]).

use std::sync::Arc;

use async_trait::async_trait;
use mirage_core::World;
use mirage_core::tools::openai::Browser;
use mirage_eval::{TurnFailure, web_turn};
use mirage_inspect::ChatMessage;
use mirage_model::names::resolve;
use mirage_model::{LoopConfig, Model};
use serde_json::{Map, Value};

/// The engine name of [`DirectEngine`], as chats record it and the CLI and the app offer it: the
/// name a run's provenance gives the same turn.
pub use mirage_eval::turn::DIRECT;
/// The engine name of [`crate::ClaudeCodeEngine`].
pub const CLAUDE_CODE: &str = crate::Client::ClaudeCode.name();

/// Hears each message of a turn as it is added: an assistant message, or one tool result.
pub type OnMessage<'a> = &'a (dyn Fn(ChatMessage) + Send + Sync);

#[derive(Debug, Clone, Default)]
pub struct Turn {
    /// The turn's messages, in order (each was also handed to `on_message`).
    pub messages: Vec<ChatMessage>,
    /// Why the turn ended, in Inspect's names (`stop`, `tool_calls`, `content_filter`, ...).
    pub stop_reason: Option<String>,
    /// Engine state the next turn gets back as [`TurnContext::meta`].
    pub meta: Map<String, Value>,
}

pub struct TurnContext {
    pub chat_id: String,
    /// The assistant node this turn fills.
    pub node_id: String,
    /// The environment folder.
    pub environment: String,
    /// An Inspect model name, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    pub system: String,
    /// Whether a client reads its own system prompt with `system`, or `system` alone.
    pub client_prompt: crate::tree::ClientPrompt,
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
    pub message: String,
}

impl TurnError {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        TurnError { kind: kind.into(), message: message.into() }
    }
}

#[async_trait]
pub trait Engine: Send + Sync {
    /// Why this engine can't run `model` (an Inspect model name), or None when it can.
    fn check_model(&self, _model: &str) -> Option<String> {
        None
    }

    /// Runs one turn, handing each message to `on_message` as it is added.
    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError>;
}

pub struct DirectEngine {
    model: Arc<dyn Model>,
}

/// The key a Direct turn's `meta` keeps the conversation's `web.run` state under (`mirage_core`'s
/// `Browser`: the call count, and the URL each reference id the model was given names). Only an OpenAI
/// model's turns have any: the model refers back to a result of an earlier turn by its id (`turn0search0`),
/// so the state goes from each turn to the next. Claude's tools keep none, and its turns' `meta` is empty.
pub const WEB_RUN_STATE: &str = "web_run";

impl DirectEngine {
    /// Turns answered by `model` (a provider's client, a router over them, or a `ScriptedModel` in tests), cut off after
    /// [`LoopConfig::default`]'s 40 model calls.
    pub fn new(model: Arc<dyn Model>) -> Self {
        DirectEngine { model }
    }
}

#[async_trait]
impl Engine for DirectEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        resolve(model).err().map(|e| format!("the direct engine can't run it: {e}"))
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        if let Some(refused) = self.check_model(&ctx.model) {
            return Err(TurnError::new("ChatError", refused));
        }
        // The conversation's `web.run` state, as the turn this one follows left it. A chat saved before the state
        // was kept, or a first turn, starts a new one.
        let browser: Browser = ctx.meta.get(WEB_RUN_STATE).and_then(|state| serde_json::from_value(state.clone()).ok()).unwrap_or_default();
        let turn = web_turn(&*self.model, &ctx.model, ctx.world.clone(), &ctx.history, browser, &LoopConfig::default(), &mut |m| on_message(m.clone())).await;
        // Saved with this turn's node, so each branch below it carries on from here and none changes another's.
        let mut meta = Map::new();
        if turn.browser != Browser::default() {
            meta.insert(WEB_RUN_STATE.to_owned(), serde_json::to_value(&turn.browser).unwrap_or(Value::Null));
        }
        match turn.end {
            Ok(end) => Ok(Turn { messages: turn.messages, stop_reason: Some(end.stop_reason().to_owned()), meta }),
            Err(e @ TurnFailure::Model(_)) => Err(TurnError::new("ModelError", e.to_string())),
            Err(e @ TurnFailure::Web(_)) => Err(TurnError::new("WebError", e.to_string())),
        }
    }
}
