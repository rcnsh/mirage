//! The tool loop: call the model, run the client tools it calls, send the results back, until it answers.
//! It does what Inspect's `generate(tool_calls="loop")` does.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use serde_json::Value;

use crate::error::{CONTENT_FILTER_REFUSAL, Error};
use crate::provenance::{ModelProvenance, Origin};
use crate::types::{Content, ContentBlock, Message, Request, Response, StopReason, ToolResultBlock, ToolUseBlock};

#[async_trait]
pub trait Model: Send + Sync {
    async fn generate(&self, request: &Request) -> Result<Response, Error>;

    /// The model this one answers with now, fixed, for a caller that wants every call of a run to go to one
    /// place: a model whose client can change while it is in use (the app's, when Settings change) returns the
    /// client it would call now. None, the default, means this model never changes.
    fn pinned(&self) -> Option<Arc<dyn Model>> {
        None
    }

    /// Where this model's calls go, for a run's log; never credentials.
    fn provenance(&self) -> ModelProvenance {
        ModelProvenance::of(Origin::Unknown)
    }

    /// Where its calls for `model` go (a name in any form [`crate::names`] takes): what a run records for its
    /// subject and its judge. One that sends each model to its provider's client (a [`crate::Router`]) answers
    /// for the client `model` goes to; any other has one answer, [`provenance`](Self::provenance). A model that
    /// wraps another passes the question on.
    fn provenance_for(&self, _model: &str) -> ModelProvenance {
        self.provenance()
    }

    /// `model`'s reasoning levels as its route lists them, or None where the route can't say: then the caller
    /// goes by [`crate::reasoning::table`]. A model that wraps another passes the question on.
    async fn levels(&self, _model: &str) -> Option<crate::Levels> {
        None
    }

    /// The route `model` is reached by, where it is an endpoint's: what a run reads of it before its first call.
    /// None for a model on its maker's API. A model that wraps another passes the question on.
    async fn route(&self, _model: &str) -> Option<crate::Route> {
        None
    }
}

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, call: &ToolUseBlock) -> Result<ToolOutput, ToolError>;
}

/// What a tool call gave its model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    /// A file the tool hands over after its text, as the `document` block the model reads it in.
    pub document: Option<Value>,
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        ToolOutput { text, document: None }
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// A tool failure the model is told about, as an `is_error` tool result, or one that ends the loop.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    pub message: String,
    /// The tools can't go on, and no answer to the call would be honest: the loop ends with
    /// [`Error::Tool`] and the model hears nothing.
    pub stops: bool,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        ToolError { message: message.into(), stops: false }
    }

    pub fn stopping(message: impl Into<String>) -> Self {
        ToolError { message: message.into(), stops: true }
    }
}

/// The tool result block for `call_id`, formatted as Inspect sent it: a list with one text block on success
/// (`(no content)` for empty output) and the file after it where there is one, and the bare error message with
/// `is_error` on failure.
pub fn tool_result(call_id: &str, result: &Result<ToolOutput, ToolError>) -> ContentBlock {
    let (content, is_error) = match result {
        Ok(output) => {
            let text = if output.text.is_empty() { "(no content)" } else { &output.text };
            (Content::Blocks(std::iter::once(ContentBlock::text(text)).chain(output.document.clone().map(ContentBlock::Other)).collect()), false)
        }
        // The API rejects an error result with no content.
        Err(e) => (Content::Text(if e.message.is_empty() { "error".into() } else { e.message.clone() }), true),
    };
    ContentBlock::ToolResult(ToolResultBlock { tool_use_id: call_id.to_owned(), content: Some(content), is_error: Some(is_error), extra: Default::default() })
}

#[derive(Clone, Debug)]
pub struct LoopConfig {
    /// The most model calls in one loop: 40 by default.
    pub max_model_calls: u32,
}

impl Default for LoopConfig {
    fn default() -> Self {
        LoopConfig { max_model_calls: 40 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopEnd {
    /// The model replied without calling a client tool; the reply's stop reason.
    Answered(Option<StopReason>),
    /// The provider's output filter blocked the reply (`Error::ContentFiltered`). The loop recorded Inspect's
    /// stock refusal as the assistant message, as Inspect does. `partial` is what had arrived of the reply.
    ContentFiltered { message: String, partial: Vec<ContentBlock> },
    /// `max_model_calls` was reached while the model was still calling tools.
    MaxModelCalls,
}

impl LoopEnd {
    /// The stop reason mirage records for the turn: Inspect's `StopReason` names (`stop`, `tool_calls`,
    /// `max_tokens`, `content_filter`, `unknown`), plus `max_model_calls` for the loop's own limit.
    pub fn stop_reason(&self) -> &'static str {
        match self {
            LoopEnd::Answered(Some(reason)) => reason.inspect(),
            LoopEnd::Answered(None) => "unknown",
            LoopEnd::ContentFiltered { .. } => "content_filter",
            LoopEnd::MaxModelCalls => "max_model_calls",
        }
    }
}

/// Calls `model` with `request`, runs each client `tool_use` through `executor` (concurrently, results in call
/// order), appends one user message with the results, and repeats until the model stops calling tools or a
/// limit in `config` is reached. `on_message` hears each assistant message and each tool-result message as it
/// is appended. A `pause_turn` reply is sent back to continue.
pub async fn run_tool_loop<F>(model: &dyn Model, mut request: Request, executor: &dyn ToolExecutor, config: &LoopConfig, mut on_message: F) -> Result<LoopEnd, Error>
where
    F: FnMut(&Message) + Send,
{
    let mut push = |request: &mut Request, message: Message| {
        on_message(&message);
        request.messages.push(message);
    };
    for _ in 0..config.max_model_calls {
        let reply = match model.generate(&request.with_cache_breakpoints()).await {
            Ok(reply) => reply,
            Err(Error::ContentFiltered { message, partial, .. }) => {
                push(&mut request, Message::assistant(vec![ContentBlock::text(CONTENT_FILTER_REFUSAL)]));
                return Ok(LoopEnd::ContentFiltered { message, partial });
            }
            Err(error) => return Err(error),
        };
        let calls: Vec<ToolUseBlock> = reply.tool_uses().cloned().collect();
        push(&mut request, reply.to_message());

        let paused = reply.stop_reason == Some(StopReason::PauseTurn);
        if calls.is_empty() && !paused {
            return Ok(LoopEnd::Answered(reply.stop_reason));
        }
        if calls.is_empty() {
            continue;
        }
        let results = join_all(calls.iter().map(|call| executor.execute(call))).await;
        if let Some(stop) = results.iter().filter_map(|r| r.as_ref().err()).find(|e| e.stops) {
            return Err(Error::Tool(stop.message.clone()));
        }
        let blocks = calls.iter().zip(&results).map(|(call, result)| tool_result(&call.id, result)).collect();
        push(&mut request, Message::user_blocks(blocks));
    }
    Ok(LoopEnd::MaxModelCalls)
}
