//! A sample answered by a real client (Claude Code, Codex) on its own sign-in, in place of mirage's tool loop on
//! the model's API.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use indexmap::IndexMap;
use mirage_core::World;
use mirage_inspect::{ChatMessage, ModelUsage};
use serde_json::{Map, Value};

use crate::judges::JudgeEngine;

pub struct ClientTurn {
    /// Unique across every sample of every run, and limited to a gateway connection name's characters
    /// (`[A-Za-z0-9._~-]`): the client runs as that connection for the turn.
    pub id: String,
    pub environment: PathBuf,
    pub model: String,
    pub system: String,
    /// The system message, then the prompt. A client starts a new conversation for each sample, so it reads the
    /// last message as its prompt.
    pub messages: Vec<ChatMessage>,
    pub world: Arc<World>,
    /// Already checked against the client's levels for the model.
    pub reasoning: mirage_model::Reasoning,
    /// The run's limit: Claude Code takes it as `--max-turns`, and the gateway holds Codex to it.
    pub max_model_calls: u32,
}

#[derive(Debug)]
pub struct ClientAnswer {
    /// A turn that failed keeps the messages it added before it failed.
    pub messages: Vec<ChatMessage>,
    /// Ok: why it stopped, in Inspect's names (`stop`, `content_filter`, ...), or `max_model_calls` at the run's
    /// limit. Err: why it failed.
    pub end: Result<Option<String>, String>,
    /// Kept in the sample's metadata under `client` (its session's id, `unlogged_fetches`).
    pub meta: Map<String, Value>,
    /// The tokens the client says its calls used, by Inspect model name; empty where it didn't say.
    pub usage: IndexMap<String, ModelUsage>,
}

#[async_trait]
pub trait ClientSubject: Send + Sync {
    fn engine(&self) -> JudgeEngine;

    /// Why it can't run `model` (an Inspect name), if it can't.
    fn check_model(&self, model: &str) -> Option<String>;

    async fn answer(&self, turn: ClientTurn) -> ClientAnswer;

    /// `model`'s reasoning levels as the client lists them, with its own default, or None where it can't say.
    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        None
    }
}
