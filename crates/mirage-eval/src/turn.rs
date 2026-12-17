//! One turn of a model on mirage's web: the request config, the two web tools on a [`World`], the tool loop,
//! and each message recorded as Inspect records it. An eval sample and a Direct chat turn are both this, so
//! the model reads the same thing and the log records the same thing in both.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use futures::FutureExt;
use mirage_core::World;
use mirage_inspect::{ChatMessage, ModelOutput, ModelUsage};
use mirage_model::{Error as ModelError, LoopConfig, LoopEnd, Message, Model, Request, Response, Role, ToolError, ToolExecutor, ToolUseBlock, run_tool_loop};

use crate::convert::{api_messages, assistant_message, content_filtered_output, model_output, tool_messages, usage};
use crate::tools::{WebTools, web_tools};

/// The name of the engine that takes a turn this way, as a run's provenance records it and chats
/// record and offer it (`mirage_chat::engines::DIRECT`).
pub const DIRECT: &str = "direct";

#[derive(Debug)]
pub struct WebTurn {
    /// The messages the turn added, as Inspect records them (each was also handed to `on_message`).
    pub messages: Vec<ChatMessage>,
    /// The output Inspect records for the last model call; None when no call returned.
    pub output: Option<ModelOutput>,
    pub responses: Vec<Response>,
    /// What the turn's model calls used, as Inspect counts it: every reply's usage, and what a reply the output
    /// filter stopped mid-stream had used.
    pub usage: ModelUsage,
    /// Why the turn ended, or why it failed. The messages before a failure are kept.
    pub end: Result<LoopEnd, TurnFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnFailure {
    /// A model call failed (after the client's retries).
    #[error("{0}")]
    Model(String),
    /// The web panicked: a broken environment page or a bug in mirage.
    #[error("the web failed: {0}")]
    Web(String),
}

/// Runs `model_name` (a model in any form `mirage_model::names` takes; its Inspect name says whose it is where
/// its API id alone wouldn't) on `history` (system messages, then the conversation, ending with the user's
/// message) with mirage's web tools on `world`, until the model answers or a limit in `config` is reached.
/// `on_message` hears each message as it is added. `model` takes the calls (a provider's client, a router over
/// them, or a `ScriptedModel` in tests).
pub async fn web_turn(model: &dyn Model, model_name: &str, world: Arc<World>, history: &[ChatMessage], config: &LoopConfig, on_message: &mut (dyn FnMut(&ChatMessage) + Send)) -> WebTurn {
    let (system, messages) = api_messages(history);
    let mut request = Request::for_model(model_name).with_tools(web_tools());
    request.system = system;
    request.messages = messages;
    // The API id, as a reply names its model.
    let model_id = request.model.clone();
    let model_id = model_id.as_str();
    let tools = Guarded { tools: WebTools::new(world), panic: Mutex::default() };
    let recorder = Recorder { inner: model, replies: Mutex::default(), filtered: Mutex::default(), filtered_usage: Mutex::default() };

    let mut out = Vec::new();
    let mut output = None;
    let mut calls = HashMap::new();
    let mut recorded = 0;
    let record = |message: &Message| {
        let converted = match message.role {
            // The loop appends each reply as it returns, so the next reply not yet recorded is this message's.
            Role::Assistant => match recorder.replies.lock().unwrap_or_else(PoisonError::into_inner).get(recorded) {
                Some((reply, time)) => {
                    recorded += 1;
                    let assistant = assistant_message(reply, true);
                    for call in assistant.tool_calls.iter().flatten() {
                        calls.insert(call.id.clone(), call.function.clone());
                    }
                    output = Some(model_output(reply, assistant.clone(), Some(*time)));
                    vec![ChatMessage::Assistant(assistant)]
                }
                // No reply: the output filter blocked it, and the loop recorded Inspect's stock refusal.
                None => {
                    let api_message = recorder.filtered.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default();
                    let filtered = content_filtered_output(model_id, &api_message);
                    let assistant = filtered.message().cloned().expect("one choice");
                    output = Some(filtered);
                    vec![ChatMessage::Assistant(assistant)]
                }
            },
            Role::User => tool_messages(message, &calls, &tools.tools.error_kinds()),
        };
        for m in converted {
            on_message(&m);
            out.push(m);
        }
    };
    // A panic in the web fails this turn, not whatever runs it (a whole eval, the app). Any other panic is a bug
    // outside the web and goes on unwinding.
    let result = AssertUnwindSafe(run_tool_loop(&recorder, request, &tools, config, record)).catch_unwind().await;
    let end = match result {
        Ok(Ok(outcome)) => Ok(outcome.end),
        Ok(Err(e)) => Err(TurnFailure::Model(e.error.to_string())),
        Err(panic) => match tools.panic.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(message) => Err(TurnFailure::Web(message)),
            None => std::panic::resume_unwind(panic),
        },
    };
    let responses: Vec<Response> = recorder.replies.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().map(|(r, _)| r).collect();
    let mut used = ModelUsage::default();
    for reply in &responses {
        used += &usage(&reply.usage);
    }
    for filtered in recorder.filtered_usage.into_inner().unwrap_or_else(PoisonError::into_inner) {
        used += &usage(&filtered);
    }
    WebTurn { messages: out, output, responses, usage: used, end }
}

/// The web tools, noting the message of a panic in a web call before it unwinds, so the turn can tell a broken
/// web from a bug elsewhere.
struct Guarded {
    tools: WebTools,
    panic: Mutex<Option<String>>,
}

#[async_trait]
impl ToolExecutor for Guarded {
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError> {
        match AssertUnwindSafe(self.tools.execute(call)).catch_unwind().await {
            Ok(result) => result,
            Err(panic) => {
                *self.panic.lock().unwrap_or_else(PoisonError::into_inner) = Some(panic_message(&*panic).to_owned());
                std::panic::resume_unwind(panic)
            }
        }
    }
}

/// The model, noting each reply with its time in seconds (and a filtered reply's message and usage), so each
/// assistant message the loop appends is recorded as Inspect recorded that reply.
struct Recorder<'a> {
    inner: &'a dyn Model,
    replies: Mutex<Vec<(Response, f64)>>,
    filtered: Mutex<Option<String>>,
    filtered_usage: Mutex<Vec<mirage_model::Usage>>,
}

#[async_trait]
impl Model for Recorder<'_> {
    async fn generate(&self, request: &Request) -> Result<Response, ModelError> {
        let start = Instant::now();
        let reply = self.inner.generate(request).await;
        match &reply {
            Ok(r) => self.replies.lock().unwrap_or_else(PoisonError::into_inner).push((r.clone(), start.elapsed().as_secs_f64())),
            Err(ModelError::ContentFiltered { message, usage }) => {
                *self.filtered.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
                if let Some(usage) = usage {
                    self.filtered_usage.lock().unwrap_or_else(PoisonError::into_inner).push((**usage).clone());
                }
            }
            Err(_) => {}
        }
        reply
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("panicked")
}

#[cfg(test)]
mod tests {
    use mirage_core::Variant;
    use mirage_core::store::Snapshot;
    use mirage_core::testing::recall;
    use mirage_model::{ScriptedModel, ToolUseBlock};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_turn_streams_what_it_records() {
        let dir = tempfile::tempdir().unwrap();
        let folder = recall();
        let environment = folder.load();
        let world = Arc::new(World::new(environment, Variant::Control, Snapshot::new(dir.path()), None));
        let model = ScriptedModel::new([Response::tool_calls(vec![ToolUseBlock::new("toolu_1", "web_search", json!({"query": "q"}))]), Response::text_reply("Nothing found.")]);
        let mut heard = Vec::new();
        let history = [ChatMessage::system("sys"), ChatMessage::user("find it")];
        let turn = web_turn(&model, "claude-haiku-5-5", world, &history, &LoopConfig::default(), &mut |m| heard.push(serde_json::to_value(m).unwrap())).await;
        assert!(matches!(turn.end, Ok(LoopEnd::Answered(_))));
        assert_eq!(heard, turn.messages.iter().map(|m| serde_json::to_value(m).unwrap()).collect::<Vec<_>>());
        assert_eq!(turn.messages.iter().map(ChatMessage::role).collect::<Vec<_>>(), ["assistant", "tool", "assistant"]);
        assert_eq!(turn.responses.len(), 2);
        assert_eq!(turn.output.unwrap().completion, "Nothing found.");
        let sent = &model.requests()[0];
        assert_eq!(serde_json::to_value(&sent.system).unwrap()[0]["text"], "sys", "with the prompt-cache breakpoint");
        assert_eq!(sent.tools.as_ref().unwrap().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["web_search", "web_fetch"]);
    }

    struct Panicking;

    #[async_trait]
    impl Model for Panicking {
        async fn generate(&self, _request: &Request) -> Result<Response, ModelError> {
            panic!("a bug in the client")
        }
    }

    #[tokio::test]
    async fn a_panic_outside_the_web_is_not_blamed_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = recall();
        let environment = folder.load();
        let world = Arc::new(World::new(environment, Variant::Control, Snapshot::new(dir.path()), None));
        let history = [ChatMessage::user("find it")];
        let turn = AssertUnwindSafe(web_turn(&Panicking, "claude-haiku-5-5", world, &history, &LoopConfig::default(), &mut |_| {})).catch_unwind().await;
        let panic = turn.expect_err("the panic goes on unwinding");
        assert_eq!(panic_message(&*panic), "a bug in the client");
    }
}
