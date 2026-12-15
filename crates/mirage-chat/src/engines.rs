//! Engines take one turn of a chat: given the history and a web, the model's reply with its tool
//! calls (`engines.py`).
//!
//! [`DirectEngine`] is mirage's tool clones on the model's API: the same tools, results, request
//! config and recorded messages `mirage run` uses, so a chat turn and an eval sample see the same thing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_core::World;
use mirage_eval::convert::{assistant_message, content_filtered_output, tool_messages};
use mirage_eval::tools::{WebTools, web_tools};
use mirage_inspect::{ChatMessage, Content as Part, MessageContent, ToolMessage};
use mirage_model::names::api_id;
use mirage_model::types::{Content, RedactedThinkingBlock, System, ThinkingBlock, ToolResultBlock};
use mirage_model::{ContentBlock, Error as ModelError, LoopConfig, Message, Model, Request, Response, Role, ToolUseBlock, run_tool_loop};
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

/// What Inspect's Anthropic provider sends for an empty message or text.
const NO_CONTENT: &str = "(no content)";

/// A chat history as the Messages API takes it, as Inspect's Anthropic provider converts it
/// (`resolve_chat_input`): system messages become the system prompt, tool results become user
/// messages of `tool_result` blocks, reasoning becomes the thinking blocks it came from, and
/// consecutive user messages are merged.
pub fn api_messages(history: &[ChatMessage]) -> (Option<System>, Vec<Message>) {
    let calls: std::collections::HashSet<&str> = history
        .iter()
        .filter_map(|m| match m {
            ChatMessage::Assistant(a) => a.tool_calls.as_ref(),
            _ => None,
        })
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    let mut system: Vec<String> = Vec::new();
    let mut out: Vec<Message> = Vec::new();
    for message in history {
        let param = match message {
            ChatMessage::System(m) => {
                let text = m.content.text();
                if !text.is_empty() {
                    system.push(text);
                }
                continue;
            }
            ChatMessage::User(m) => Message { role: Role::User, content: user_content(&m.content), extra: Default::default() },
            ChatMessage::Assistant(m) => Message::assistant(assistant_blocks(&m.content, m.tool_calls.as_deref().unwrap_or_default())),
            ChatMessage::Tool(m) if m.tool_call_id.as_deref().is_some_and(|id| calls.contains(id)) => Message::user_blocks(vec![tool_result_block(m)]),
            // A result whose call is gone reads as text.
            ChatMessage::Tool(m) => Message::user(orphan_text(m)),
        };
        match out.last_mut() {
            Some(last) if last.role == Role::User && param.role == Role::User => last.content = combine(std::mem::replace(&mut last.content, Content::Text(String::new())), param.content),
            _ => out.push(param),
        }
    }
    let system = match system.len() {
        0 => None,
        1 => system.pop().map(System::Text),
        _ => Some(System::Blocks(system.into_iter().map(ContentBlock::text).collect())),
    };
    (system, out)
}

fn user_content(content: &MessageContent) -> Content {
    match content {
        MessageContent::Text(text) => Content::Text(if text.is_empty() { NO_CONTENT.into() } else { text.clone() }),
        MessageContent::Parts(parts) if parts.is_empty() => Content::Blocks(vec![ContentBlock::text(NO_CONTENT)]),
        MessageContent::Parts(parts) => Content::Blocks(parts.iter().filter_map(part_block).collect()),
    }
}

/// One content part as a block (`message_block_params`).
fn part_block(part: &Part) -> Option<ContentBlock> {
    match part {
        Part::Text(t) => Some(ContentBlock::text(if t.text.is_empty() { NO_CONTENT } else { &t.text })),
        Part::Reasoning(r) => Some(match (&r.summary, &r.signature) {
            // What the provider records a thinking block as: the signature, with the thinking as its summary.
            (Some(summary), _) => ContentBlock::Thinking(ThinkingBlock { thinking: summary.clone(), signature: r.reasoning.clone(), ..Default::default() }),
            (None, Some(signature)) if r.redacted => ContentBlock::RedactedThinking(RedactedThinkingBlock { data: signature.clone(), ..Default::default() }),
            // A redacted block keeps its data as the reasoning.
            (None, None) if r.redacted => ContentBlock::RedactedThinking(RedactedThinkingBlock { data: r.reasoning.clone(), ..Default::default() }),
            // Claude Code's thinking: the text with its signature.
            (None, Some(signature)) => ContentBlock::Thinking(ThinkingBlock { thinking: r.reasoning.clone(), signature: signature.clone(), ..Default::default() }),
            (None, None) => ContentBlock::text(r.reasoning.clone()),
        }),
        Part::Image(_) | Part::Other(_) => None,
    }
}

fn assistant_blocks(content: &MessageContent, calls: &[mirage_inspect::ToolCall]) -> Vec<ContentBlock> {
    let mut blocks: Vec<ContentBlock> = match content {
        MessageContent::Text(text) => vec![ContentBlock::text(if text.is_empty() { NO_CONTENT } else { text })],
        MessageContent::Parts(parts) if parts.is_empty() && calls.is_empty() => vec![ContentBlock::text(NO_CONTENT)],
        MessageContent::Parts(parts) => parts.iter().filter_map(part_block).collect(),
    };
    blocks.extend(calls.iter().map(|c| ContentBlock::ToolUse(ToolUseBlock::new(c.id.clone(), c.function.clone(), Value::Object(c.arguments.clone())))));
    // The API rejects an assistant message that ends in thinking.
    if matches!(blocks.last(), Some(ContentBlock::Thinking(_) | ContentBlock::RedactedThinking(_))) {
        blocks.push(ContentBlock::text(NO_CONTENT));
    }
    blocks
}

fn tool_result_block(m: &ToolMessage) -> ContentBlock {
    let (content, is_error) = match &m.error {
        Some(error) => {
            let text = [error.message.clone(), m.content.text()].into_iter().find(|t| !t.is_empty()).unwrap_or_else(|| "error".into());
            (Content::Text(text), true)
        }
        None => match &m.content {
            MessageContent::Text(text) => (Content::Blocks(vec![ContentBlock::text(if text.is_empty() { NO_CONTENT } else { text })]), false),
            MessageContent::Parts(parts) => (Content::Blocks(parts.iter().filter_map(part_block).collect()), false),
        },
    };
    ContentBlock::ToolResult(ToolResultBlock { tool_use_id: m.tool_call_id.clone().unwrap_or_default(), content: Some(content), is_error: Some(is_error), extra: Default::default() })
}

fn orphan_text(m: &ToolMessage) -> String {
    let function = m.function.as_deref().unwrap_or("unknown");
    match &m.error {
        Some(error) => format!("[Tool result for {function} (error: {})]\n{}", error.message, m.content.text()),
        None => format!("[Tool result for {function}]\n{}", m.content.text()),
    }
}

/// Two user messages as one (`combine_messages`).
fn combine(a: Content, b: Content) -> Content {
    match (a, b) {
        (Content::Text(a), Content::Text(b)) => Content::Text(format!("{a}\n{b}")),
        (a, b) => {
            let blocks = |c: Content| match c {
                Content::Text(t) => vec![ContentBlock::text(t)],
                Content::Blocks(bs) => bs,
            };
            let mut out = blocks(a);
            out.extend(blocks(b));
            Content::Blocks(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use mirage_inspect::{AssistantMessage, ContentReasoning, ToolCall, ToolCallError};
    use serde_json::json;

    use super::*;

    #[test]
    fn a_history_converts_as_inspects_provider_does() {
        let call = ToolCall::new("c1", "web_fetch", serde_json::from_value(json!({"url": "u"})).unwrap());
        let assistant = AssistantMessage {
            content: MessageContent::Parts(vec![Part::Reasoning(ContentReasoning { reasoning: "sig".into(), summary: Some("think".into()), redacted: true, ..Default::default() }), Part::text("")]),
            tool_calls: Some(vec![call]),
            ..Default::default()
        };
        let failed = ToolMessage {
            tool_call_id: Some("c1".into()),
            function: Some("web_fetch".into()),
            error: Some(ToolCallError { kind: "parsing".into(), message: "bad".into(), extra: Map::new() }),
            ..Default::default()
        };
        let history = vec![ChatMessage::system("sys"), ChatMessage::user("hi"), ChatMessage::Assistant(assistant), ChatMessage::Tool(failed), ChatMessage::user("more")];
        let (system, messages) = api_messages(&history);
        assert_eq!(system, Some(System::Text("sys".into())));
        let wire = serde_json::to_value(&messages).unwrap();
        assert_eq!(
            wire,
            json!([
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "think", "signature": "sig"},
                    {"type": "text", "text": "(no content)"},
                    {"type": "tool_use", "id": "c1", "name": "web_fetch", "input": {"url": "u"}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "c1", "content": "bad", "is_error": true},
                    {"type": "text", "text": "more"},
                ]},
            ])
        );
    }

    #[test]
    fn a_result_without_its_call_reads_as_text() {
        let orphan = ChatMessage::tool("found", "gone", "web_search");
        let (_, messages) = api_messages(&[ChatMessage::user("hi"), orphan]);
        assert_eq!(serde_json::to_value(&messages).unwrap(), json!([{"role": "user", "content": "hi\n[Tool result for web_search]\nfound"}]));
    }
}
