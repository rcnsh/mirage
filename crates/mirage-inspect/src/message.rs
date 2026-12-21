//! Chat messages, content parts and tool calls (`inspect_ai.model.ChatMessage` and friends).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ids::short_uuid;

/// Fields a type doesn't model, kept as read so a log round-trips through a newer or older Inspect.
pub type Extra = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ChatMessage {
    System(SystemMessage),
    User(UserMessage),
    Assistant(AssistantMessage),
    Tool(ToolMessage),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    /// Message id (Inspect fills a short UUID when it creates one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: MessageContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: MessageContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: MessageContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: MessageContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolCallError>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ChatMessage {
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemMessage { id: Some(short_uuid()), content: MessageContent::Text(text.into()), ..Default::default() })
    }

    pub fn user(content: impl Into<MessageContent>) -> Self {
        Self::User(UserMessage { id: Some(short_uuid()), content: content.into(), ..Default::default() })
    }

    pub fn assistant(content: impl Into<MessageContent>, model: Option<String>) -> Self {
        Self::Assistant(AssistantMessage { id: Some(short_uuid()), content: content.into(), source: Some("generate".into()), model, ..Default::default() })
    }

    pub fn tool(content: impl Into<MessageContent>, tool_call_id: impl Into<String>, function: impl Into<String>) -> Self {
        Self::Tool(ToolMessage { id: Some(short_uuid()), content: content.into(), tool_call_id: Some(tool_call_id.into()), function: Some(function.into()), ..Default::default() })
    }

    pub fn role(&self) -> &'static str {
        match self {
            Self::System(_) => "system",
            Self::User(_) => "user",
            Self::Assistant(_) => "assistant",
            Self::Tool(_) => "tool",
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::System(m) => m.id.as_deref(),
            Self::User(m) => m.id.as_deref(),
            Self::Assistant(m) => m.id.as_deref(),
            Self::Tool(m) => m.id.as_deref(),
        }
    }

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<Content>),
}

impl Default for MessageContent {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl MessageContent {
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

/// One content part, tagged by `type`. Types not modelled here (audio, video, data, tool_use, and
/// any a newer Inspect adds) are kept whole in [`Content::Other`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text(ContentText),
    Reasoning(ContentReasoning),
    Image(ContentImage),
    Document(ContentDocument),
    #[serde(untagged)]
    Other(Map<String, Value>),
}

impl Content {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(ContentText { text: text.into(), ..Default::default() })
    }

    pub fn kind(&self) -> &str {
        match self {
            Self::Text(_) => "text",
            Self::Reasoning(_) => "reasoning",
            Self::Image(_) => "image",
            Self::Document(_) => "document",
            Self::Other(map) => map.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentText {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentReasoning {
    /// The reasoning (for a redacted block, the provider's opaque data).
    pub reasoning: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub redacted: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentImage {
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A file, such as a PDF a tool handed its model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentDocument {
    /// A path, or the file as a base64 data URL.
    pub document: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub citations: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ContentDocument {
    /// `data` is the file in base64. Named as Inspect names a file given as a data URL, `document` and the
    /// type's second part.
    pub fn inline(mime_type: &str, data: &str) -> Self {
        let extension = mime_type.rsplit('/').next().unwrap_or_default();
        ContentDocument { document: format!("data:{mime_type};base64,{data}"), filename: format!("document.{extension}"), mime_type: mime_type.to_owned(), citations: false, extra: Extra::new() }
    }

    /// The file in base64, where the part holds it as a data URL.
    pub fn base64(&self) -> Option<&str> {
        self.document.strip_prefix("data:")?.split_once(";base64,").map(|(_, data)| data)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub function: String,
    pub arguments: Map<String, Value>,
    /// Set when the model's arguments couldn't be parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ToolCallContent>,
    #[serde(rename = "type", default = "function_kind")]
    pub kind: String,
    #[serde(flatten)]
    pub extra: Extra,
}

fn function_kind() -> String {
    "function".into()
}

impl ToolCall {
    pub fn new(id: impl Into<String>, function: impl Into<String>, arguments: Map<String, Value>) -> Self {
        Self { id: id.into(), function: function.into(), arguments, parse_error: None, view: None, kind: function_kind(), extra: Extra::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub format: String,
    #[serde(default)]
    pub content: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallError {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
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
