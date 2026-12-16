//! The tool loop: call the model, run the client tools it calls, send the results back, until it answers.
//! It does what Inspect's `generate(tool_calls="loop")` and the Python direct chat engine did for mirage.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;

use crate::error::{CONTENT_FILTER_REFUSAL, Error};
use crate::provenance::ModelProvenance;
use crate::types::{Content, ContentBlock, Message, Request, Response, StopReason, ToolResultBlock, ToolUseBlock, Usage};

/// Something that answers Messages API requests: the real `Client`, or a `ScriptedModel` in tests.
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
}

/// Runs the client tools a model calls.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// The text result of `call`, or the error the model is shown instead.
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError>;
}

/// A tool failure the model is told about, as an `is_error` tool result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    /// What the model reads.
    pub message: String,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        ToolError { message: message.into() }
    }

    /// Inspect's error for a call to a tool it doesn't have.
    pub fn unknown_tool(name: &str) -> Self {
        ToolError::new(format!("Tool {name} not found"))
    }
}

impl From<String> for ToolError {
    fn from(message: String) -> Self {
        ToolError { message }
    }
}

impl From<&str> for ToolError {
    fn from(message: &str) -> Self {
        ToolError::new(message)
    }
}

/// The tool result block for `call_id`, formatted as Inspect sent it: a list with one text block on success
/// (`(no content)` for empty output), and the bare error message with `is_error` on failure.
pub fn tool_result(call_id: &str, result: &Result<String, ToolError>) -> ContentBlock {
    let (content, is_error) = match result {
        Ok(text) => {
            let text = if text.is_empty() { "(no content)" } else { text };
            (Content::Blocks(vec![ContentBlock::text(text)]), false)
        }
        // The API rejects an error result with no content.
        Err(e) => (Content::Text(if e.message.is_empty() { "error".into() } else { e.message.clone() }), true),
    };
    ContentBlock::ToolResult(ToolResultBlock { tool_use_id: call_id.to_owned(), content: Some(content), is_error: Some(is_error), extra: Default::default() })
}

#[derive(Clone, Debug)]
pub struct LoopConfig {
    /// The most model calls in one loop. The Python direct engine cut a turn off at 40.
    pub max_model_calls: u32,
    /// Stop once the calls so far have used this many tokens in all (`Usage::total`).
    pub token_limit: Option<u64>,
    /// Send Inspect's cache breakpoints with each call (`Request::with_cache_breakpoints`). The messages the loop
    /// keeps and reports are left unmarked.
    pub prompt_caching: bool,
}

impl Default for LoopConfig {
    fn default() -> Self {
        LoopConfig { max_model_calls: 40, token_limit: None, prompt_caching: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopEnd {
    /// The model replied without calling a client tool; the reply's stop reason.
    Answered(Option<StopReason>),
    /// The provider's output filter blocked the reply (`Error::ContentFiltered`). The loop recorded Inspect's
    /// stock refusal as the assistant message, as Inspect does.
    ContentFiltered { message: String },
    /// `max_model_calls` was reached while the model was still calling tools.
    MaxModelCalls,
    /// `token_limit` was reached; the last reply's tool calls were not run (nor a paused turn continued).
    TokenLimit,
}

impl LoopEnd {
    /// The stop reason mirage records for the turn: Inspect's `StopReason` names (`stop`, `tool_calls`,
    /// `max_tokens`, `content_filter`, `unknown`), plus `max_model_calls` and `token_limit` for the loop's own limits.
    pub fn stop_reason(&self) -> &'static str {
        match self {
            LoopEnd::Answered(Some(reason)) => reason.inspect(),
            LoopEnd::Answered(None) => "unknown",
            LoopEnd::ContentFiltered { .. } => "content_filter",
            LoopEnd::MaxModelCalls => "max_model_calls",
            LoopEnd::TokenLimit => "token_limit",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LoopOutcome {
    /// The messages the loop added, in order: each reply, and after each the tool results.
    pub messages: Vec<Message>,
    /// Each model call's reply, in order.
    pub responses: Vec<Response>,
    /// The usage of all the calls together.
    pub usage: Usage,
    pub end: LoopEnd,
}

impl LoopOutcome {
    pub fn last_reply(&self) -> Option<&Message> {
        self.messages.iter().rev().find(|m| m.role == crate::types::Role::Assistant)
    }
}

/// A loop that failed on a model call, with what it added before the failure.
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
            Err(Error::ContentFiltered { message, usage }) => {
                if let Some(usage) = &usage {
                    out.usage.add(usage);
                }
                push(&mut request, &mut out, Message::assistant(vec![ContentBlock::text(CONTENT_FILTER_REFUSAL)]));
                out.end = LoopEnd::ContentFiltered { message };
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
        if config.token_limit.is_some_and(|limit| out.usage.total() >= limit) {
            out.end = LoopEnd::TokenLimit;
            return Ok(out);
        }
        if calls.is_empty() {
            continue;
        }
        let results = join_all(calls.iter().map(|call| executor.execute(call))).await;
        let blocks = calls.iter().zip(&results).map(|(call, result)| tool_result(&call.id, result)).collect();
        push(&mut request, &mut out, Message::user_blocks(blocks));
    }
    out.end = LoopEnd::MaxModelCalls;
    Ok(out)
}
