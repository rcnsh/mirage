//! Chat messages, content parts and tool calls (`inspect_ai.model.ChatMessage` and friends).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::short_uuid;

/// Fields a type doesn't model, kept as read so a log round-trips through a newer or older Inspect.
pub type Extra = Map<String, Value>;

/// One message in a conversation, tagged by `role`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ChatMessage {
    /// A system prompt.
    System(SystemMessage),
    /// A user turn (or the input of a sample).
    User(UserMessage),
    /// A model turn, with any tool calls it made.
    Assistant(AssistantMessage),
    /// The result of one tool call.
    Tool(ToolMessage),
}

/// A system message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    /// Message id (Inspect fills a short UUID when it creates one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The text, or a list of content parts.
    pub content: MessageContent,
    /// Where the message came from: `input`, `generate` or `operator`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A user message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    /// Message id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The text, or a list of content parts.
    pub content: MessageContent,
    /// Where the message came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Ids of the tool calls this message answers, when a user turn carries tool results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<Vec<String>>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An assistant (model) message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// Message id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The text, or content parts such as reasoning and text.
    pub content: MessageContent,
    /// Where the message came from (`generate` for a model turn).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Tool calls the model made in this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// The model that wrote the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A tool result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolMessage {
    /// Message id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The result as the model reads it.
    pub content: MessageContent,
    /// Where the message came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// The id of the call this answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// The tool's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// Set when the call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolCallError>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

impl ChatMessage {
    /// A system message with a fresh id.
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemMessage { id: Some(short_uuid()), content: MessageContent::Text(text.into()), ..Default::default() })
    }

    /// A user message with a fresh id.
    pub fn user(content: impl Into<MessageContent>) -> Self {
        Self::User(UserMessage { id: Some(short_uuid()), content: content.into(), ..Default::default() })
    }

    /// An assistant message with a fresh id, written by `model`.
    pub fn assistant(content: impl Into<MessageContent>, model: Option<String>) -> Self {
        Self::Assistant(AssistantMessage { id: Some(short_uuid()), content: content.into(), source: Some("generate".into()), model, ..Default::default() })
    }

    /// A tool result with a fresh id, answering the call `tool_call_id` to `function`.
    pub fn tool(content: impl Into<MessageContent>, tool_call_id: impl Into<String>, function: impl Into<String>) -> Self {
        Self::Tool(ToolMessage { id: Some(short_uuid()), content: content.into(), tool_call_id: Some(tool_call_id.into()), function: Some(function.into()), ..Default::default() })
    }

    /// `system`, `user`, `assistant` or `tool`.
    pub fn role(&self) -> &'static str {
        match self {
            Self::System(_) => "system",
            Self::User(_) => "user",
            Self::Assistant(_) => "assistant",
            Self::Tool(_) => "tool",
        }
    }

    /// The message id.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::System(m) => m.id.as_deref(),
            Self::User(m) => m.id.as_deref(),
            Self::Assistant(m) => m.id.as_deref(),
            Self::Tool(m) => m.id.as_deref(),
        }
    }

    /// The message content.
    pub fn content(&self) -> &MessageContent {
        match self {
            Self::System(m) => &m.content,
            Self::User(m) => &m.content,
            Self::Assistant(m) => &m.content,
            Self::Tool(m) => &m.content,
        }
    }

    /// The message's text, as Inspect's `ChatMessage.text`: text parts joined by newlines.
    pub fn text(&self) -> String {
        self.content().text()
    }

    /// The message metadata.
    pub fn metadata(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::System(m) => m.metadata.as_ref(),
            Self::User(m) => m.metadata.as_ref(),
            Self::Assistant(m) => m.metadata.as_ref(),
            Self::Tool(m) => m.metadata.as_ref(),
        }
    }

    pub(crate) fn content_mut(&mut self) -> &mut MessageContent {
        match self {
            Self::System(m) => &mut m.content,
            Self::User(m) => &mut m.content,
            Self::Assistant(m) => &mut m.content,
            Self::Tool(m) => &mut m.content,
        }
    }
}

impl From<AssistantMessage> for ChatMessage {
    fn from(message: AssistantMessage) -> Self {
        Self::Assistant(message)
    }
}

/// Message content: a plain string or a list of parts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    /// Plain text.
    Text(String),
    /// Content parts (text, reasoning, images, ...).
    Parts(Vec<Content>),
}

impl Default for MessageContent {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl MessageContent {
    /// The text: the string itself, or the text parts joined by newlines.
    pub fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    Content::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

impl From<&str> for MessageContent {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

impl From<String> for MessageContent {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<Vec<Content>> for MessageContent {
    fn from(parts: Vec<Content>) -> Self {
        Self::Parts(parts)
    }
}

/// One content part, tagged by `type`. Types not modelled here (audio, video, document, data,
/// tool_use, and any a newer Inspect adds) are kept whole in [`Content::Other`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    /// Text.
    Text(ContentText),
    /// Model reasoning (possibly redacted, holding only a signature).
    Reasoning(ContentReasoning),
    /// An image, as a URL or data URI.
    Image(ContentImage),
    /// Any other part, `type` included.
    #[serde(untagged)]
    Other(Map<String, Value>),
}

impl Content {
    /// A text part.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(ContentText { text: text.into(), ..Default::default() })
    }

    /// The part's `type`.
    pub fn kind(&self) -> &str {
        match self {
            Self::Text(_) => "text",
            Self::Reasoning(_) => "reasoning",
            Self::Image(_) => "image",
            Self::Other(map) => map.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}

/// A text part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentText {
    /// The text.
    pub text: String,
    /// Whether the text is a refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<bool>,
    /// Fields not modelled here (citations, internal, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A reasoning part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentReasoning {
    /// The reasoning (for a redacted block, the provider's opaque data).
    pub reasoning: String,
    /// A readable summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The provider's signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Whether the reasoning is redacted.
    #[serde(default)]
    pub redacted: bool,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An image part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentImage {
    /// URL or data URI.
    pub image: String,
    /// `auto`, `low`, `high` or `original`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A tool call the model made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The call id the result answers.
    pub id: String,
    /// The tool's name.
    pub function: String,
    /// The arguments.
    pub arguments: Map<String, Value>,
    /// Set when the model's arguments couldn't be parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    /// A custom view of the call for the viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ToolCallContent>,
    /// `function` or `custom`.
    #[serde(rename = "type", default = "function_kind")]
    pub kind: String,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

fn function_kind() -> String {
    "function".into()
}

impl ToolCall {
    /// A function call.
    pub fn new(id: impl Into<String>, function: impl Into<String>, arguments: Map<String, Value>) -> Self {
        Self { id: id.into(), function: function.into(), arguments, parse_error: None, view: None, kind: function_kind(), extra: Extra::new() }
    }
}

/// How the viewer shows a tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallContent {
    /// Optional title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `text` or `markdown`.
    pub format: String,
    /// The content.
    #[serde(default)]
    pub content: String,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Why a tool call failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallError {
    /// Inspect's error type, such as `parsing`, `timeout` or `unknown`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The error message.
    pub message: String,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn unknown_content_types_are_kept_whole() {
        let raw = json!({"type": "audio", "audio": "data:...", "format": "wav"});
        let part: Content = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(part.kind(), "audio");
        assert_eq!(serde_json::to_value(&part).unwrap(), raw);
    }

    #[test]
    fn text_joins_text_parts() {
        let reasoning = Content::Reasoning(ContentReasoning { reasoning: "r".into(), ..Default::default() });
        let content = MessageContent::Parts(vec![reasoning, Content::text("a"), Content::text("b")]);
        assert_eq!(content.text(), "a\nb");
    }
}
