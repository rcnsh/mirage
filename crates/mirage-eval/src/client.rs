//! A sample answered by a real client (Claude Code, Codex) on its own sign-in, in place of mirage's tool loop on
//! the model's API.
//!
//! A run whose model goes through a client ([`EvalDeps::clients`](crate::EvalDeps::clients)) hands each sample to
//! it as one [`ClientTurn`]: the system prompt and the environment's prompt, and the sample's web (tampered or
//! control). The client runs one turn of its own on that web, lent to it for the turn by mirage's gateway, and
//! hands back the messages it added, recorded as a chat turn of that client records them. The sample is then
//! judged and written as any other, so the log is an Inspect `.eval` like a run on the API.
//!
//! The client is the engine (`mirage_chat`'s `ClaudeCodeEngine` and `CodexEngine`, through `mirage_chat::subject`).
//! It isn't the same measurement as the model on the API: the client adds its own prompt, tools and generation
//! settings to every request it makes. So a log records the engine in `provenance.engine` and the subject's
//! origin as the client, and `mirage report` never pools it with the same model's API runs.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use mirage_core::World;
use mirage_inspect::ChatMessage;
use serde_json::{Map, Value};

use crate::judges::JudgeEngine;

/// One sample's turn, as a client is given it.
pub struct ClientTurn {
    /// A name for the turn no other sample of any run shares, of the characters a gateway connection's name may
    /// hold (`[A-Za-z0-9._~-]`): the client runs as that connection for the turn.
    pub id: String,
    /// The environment folder, as the run names it.
    pub environment: PathBuf,
    /// The model, as an Inspect name (`anthropic/claude-haiku-5-5`).
    pub model: String,
    /// The environment's system prompt.
    pub system: String,
    /// The conversation so far: the system message, then the prompt. A client starts a new conversation for each
    /// sample, so it reads the last message as its prompt.
    pub messages: Vec<ChatMessage>,
    /// The sample's web, which the client's searches and fetches read and log into.
    pub world: Arc<World>,
}

/// What became of a client's turn.
#[derive(Debug)]
pub struct ClientAnswer {
    /// The messages the turn added, as a chat turn of the client records them. A turn that failed keeps those it
    /// added before it failed.
    pub messages: Vec<ChatMessage>,
    /// Why it stopped, in Inspect's names (`stop`, `content_filter`, ...), or why it failed.
    pub end: Result<Option<String>, String>,
    /// What the client says of the turn beside its messages: its session's id, pages the proxy was still
    /// recording when it ended (`unlogged_fetches`). Kept in the sample's metadata under `client`.
    pub meta: Map<String, Value>,
}

/// A client that answers samples.
#[async_trait]
pub trait ClientSubject: Send + Sync {
    /// The engine it is: Claude Code or Codex.
    fn engine(&self) -> JudgeEngine;

    /// Why it can't run `model` (an Inspect name), if it can't.
    fn check_model(&self, model: &str) -> Option<String>;

    /// Runs one sample's turn to its end.
    async fn answer(&self, turn: ClientTurn) -> ClientAnswer;
}
