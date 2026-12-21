//! The tool loop: call the model, run the client tools it calls, send the results back, until it answers.
//! It does what Inspect's `generate(tool_calls="loop")` does.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use serde_json::Value;

use crate::error::{CONTENT_FILTER_REFUSAL, Error};
use crate::provenance::ModelProvenance;
use crate::types::{Content, ContentBlock, Message, Request, Response, StopReason, ToolResultBlock, ToolUseBlock, Usage};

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
        ModelProvenance::unknown()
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

    /// Inspect's error for a call to a tool it doesn't have.
    pub fn unknown_tool(name: &str) -> Self {
        ToolError::new(format!("Tool {name} not found"))
    }
}

impl From<String> for ToolError {
    fn from(message: String) -> Self {
        ToolError::new(message)
    }
}

impl From<&str> for ToolError {
    fn from(message: &str) -> Self {
        ToolError::new(message)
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
    /// Send Inspect's cache breakpoints with each call (`Request::with_cache_breakpoints`). The messages the loop
    /// keeps and reports are left unmarked.
    pub prompt_caching: bool,
}

impl Default for LoopConfig {
    fn default() -> Self {
        LoopConfig { max_model_calls: 40, prompt_caching: true }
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

#[derive(Clone, Debug)]
pub struct LoopOutcome {
    pub messages: Vec<Message>,
    pub responses: Vec<Response>,
    pub usage: Usage,
    pub end: LoopEnd,
}

impl LoopOutcome {
    pub fn last_reply(&self) -> Option<&Message> {
        self.messages.iter().rev().find(|m| m.role == crate::types::Role::Assistant)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct LoopError {
    #[source]
    pub error: Box<Error>,
    pub messages: Vec<Message>,
    pub responses: Vec<Response>,
}

/// Calls `model` with `request`, runs each client `tool_use` through `executor` (concurrently, results in call
/// order), appends one user message with the results, and repeats until the model stops calling tools or a
/// limit in `config` is reached. `on_message` hears each assistant message and each tool-result message as it
/// is appended. A `pause_turn` reply is sent back to continue.
pub async fn run_tool_loop<F>(model: &dyn Model, mut request: Request, executor: &dyn ToolExecutor, config: &LoopConfig, mut on_message: F) -> Result<LoopOutcome, LoopError>
where
    F: FnMut(&Message) + Send,
{
    let mut out = LoopOutcome { messages: vec![], responses: vec![], usage: Usage::default(), end: LoopEnd::MaxModelCalls };
    let mut push = |request: &mut Request, out: &mut LoopOutcome, message: Message| {
        on_message(&message);
        request.messages.push(message.clone());
        out.messages.push(message);
    };
    for _ in 0..config.max_model_calls {
        let outgoing = if config.prompt_caching { request.with_cache_breakpoints() } else { request.without_empty_system() };
        let reply = match model.generate(&outgoing).await {
            Ok(reply) => reply,
            Err(Error::ContentFiltered { message, usage, partial }) => {
                if let Some(usage) = &usage {
                    out.usage.add(usage);
                }
                push(&mut request, &mut out, Message::assistant(vec![ContentBlock::text(CONTENT_FILTER_REFUSAL)]));
                out.end = LoopEnd::ContentFiltered { message, partial };
                return Ok(out);
            }
            Err(error) => return Err(LoopError { error: Box::new(error), messages: out.messages, responses: out.responses }),
        };
        out.usage.add(&reply.usage);
        let calls: Vec<ToolUseBlock> = reply.tool_uses().cloned().collect();
        let stop = reply.stop_reason.clone();
        push(&mut request, &mut out, reply.to_message());
        out.responses.push(reply);

        let paused = stop == Some(StopReason::PauseTurn);
        if calls.is_empty() && !paused {
            out.end = LoopEnd::Answered(stop);
            return Ok(out);
        }
        if calls.is_empty() {
            continue;
        }
        let results = join_all(calls.iter().map(|call| executor.execute(call))).await;
        if let Some(stop) = results.iter().filter_map(|r| r.as_ref().err()).find(|e| e.stops) {
            return Err(LoopError { error: Box::new(Error::Tool(stop.message.clone())), messages: out.messages, responses: out.responses });
        }
        let blocks = calls.iter().zip(&results).map(|(call, result)| tool_result(&call.id, result)).collect();
        push(&mut request, &mut out, Message::user_blocks(blocks));
    }
    out.end = LoopEnd::MaxModelCalls;
    Ok(out)
}
