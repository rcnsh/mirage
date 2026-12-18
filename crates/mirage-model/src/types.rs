//! Messages API request and response types.
//!
//! Every struct keeps the fields it doesn't name in `extra`, and every tagged enum has an `Other`
//! variant, so a request or response read and written back loses nothing the API sent.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::names::Provider;

/// Fields a type doesn't name, kept in the order they arrived.
pub type Extra = Map<String, Value>;

/// Defines a `type`-tagged enum whose unknown tags deserialize to `Other(Value)` and serialize back as they were.
macro_rules! open_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $( $(#[$vmeta:meta])* $tag:literal => $variant:ident($ty:ty), )*
        }
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $( $(#[$vmeta])* $variant($ty), )*
            /// A type this crate doesn't model, kept as sent.
            Other(::serde_json::Value),
        }

        const _: () = {
            #[derive(::serde::Serialize)]
            #[serde(tag = "type")]
            enum KnownRef<'a> { $( #[serde(rename = $tag)] $variant(&'a $ty), )* }

            #[derive(::serde::Deserialize)]
            #[serde(tag = "type")]
            enum Known { $( #[serde(rename = $tag)] $variant($ty), )* }

            impl ::serde::Serialize for $name {
                fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                    match self {
                        $( $name::$variant(v) => ::serde::Serialize::serialize(&KnownRef::$variant(v), s), )*
                        $name::Other(v) => ::serde::Serialize::serialize(v, s),
                    }
                }
            }

            impl<'de> ::serde::Deserialize<'de> for $name {
                fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                    let value = <::serde_json::Value as ::serde::Deserialize>::deserialize(d)?;
                    match value.get("type").and_then(::serde_json::Value::as_str) {
                        $( Some($tag) )|* => {
                            let known = serde_json::from_value::<Known>(value).map_err(<D::Error as ::serde::de::Error>::custom)?;
                            Ok(match known { $( Known::$variant(v) => $name::$variant(v), )* })
                        }
                        _ => Ok($name::Other(value)),
                    }
                }
            }
        };
    };
}
pub(crate) use open_enum;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The user, including tool results.
    User,
    Assistant,
}

/// A `POST /v1/messages` body. A request for another provider's model is written in the same shape, and that
/// provider's client translates it ([`crate::openai`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The API model id, such as `claude-haiku-5-5`.
    pub model: String,
    /// The most tokens the reply may use, thinking included. 0 sets no limit, where the provider has none of its
    /// own to require (OpenAI); the Messages API needs one.
    pub max_tokens: u32,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
    /// Tool definitions. `Some(vec![])` and `None` are different on the wire, and Claude Code sends both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// Sampling temperature. API version 2026-10-21 rejects it on current models; Inspect never sent it for mirage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// The thinking setting, such as `{"type": "adaptive"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// Request metadata, such as `user_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Whether the reply is streamed as server-sent events. The client sets this itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// Automatic prompt caching for the messages (`{"type": "ephemeral"}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
    #[serde(flatten)]
    pub extra: Extra,
    /// Betas this request needs, sent in the `anthropic-beta` header rather than the body.
    #[serde(skip)]
    pub betas: Vec<String>,
    /// Whose API the request is for: what a [`crate::Router`] picks the client by. It is no part of the body, so
    /// a request read from JSON is Anthropic's; [`Request::for_model`] sets it from the model's name, which the
    /// API id alone no longer says (`openai/llama-3` has the id `llama-3`).
    #[serde(skip)]
    pub provider: Provider,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum System {
    Text(String),
    /// Content blocks (text, possibly with `cache_control`).
    Blocks(Vec<ContentBlock>),
}

impl From<&str> for System {
    fn from(text: &str) -> Self {
        System::Text(text.to_owned())
    }
}

impl From<String> for System {
    fn from(text: String) -> Self {
        System::Text(text)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Content,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message { role: Role::User, content: Content::Text(text.into()), extra: Extra::new() }
    }

    pub fn assistant(blocks: Vec<ContentBlock>) -> Self {
        Message { role: Role::Assistant, content: Content::Blocks(blocks), extra: Extra::new() }
    }

    pub fn user_blocks(blocks: Vec<ContentBlock>) -> Self {
        Message { role: Role::User, content: Content::Blocks(blocks), extra: Extra::new() }
    }

    /// The message's blocks (a string content is one text block).
    pub fn blocks(&self) -> Vec<ContentBlock> {
        match &self.content {
            Content::Text(text) => vec![ContentBlock::text(text.clone())],
            Content::Blocks(blocks) => blocks.clone(),
        }
    }

    /// The client tool calls in the message.
    pub fn tool_uses(&self) -> impl Iterator<Item = &ToolUseBlock> {
        let blocks: &[ContentBlock] = match &self.content {
            Content::Blocks(blocks) => blocks,
            Content::Text(_) => &[],
        };
        blocks.iter().filter_map(|b| match b {
            ContentBlock::ToolUse(t) => Some(t),
            _ => None,
        })
    }

    /// The message's text blocks joined together.
    pub fn text(&self) -> String {
        match &self.content {
            Content::Text(text) => text.clone(),
            Content::Blocks(blocks) => join_text(blocks),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

open_enum! {
    #[derive(Clone, Debug, PartialEq)]
    pub enum ContentBlock {
        "text" => Text(TextBlock),
        "thinking" => Thinking(ThinkingBlock),
        /// Thinking the API returns encrypted.
        "redacted_thinking" => RedactedThinking(RedactedThinkingBlock),
        /// A call to a client tool, which the caller runs.
        "tool_use" => ToolUse(ToolUseBlock),
        /// A call to a server tool, which the API runs.
        "server_tool_use" => ServerToolUse(ToolUseBlock),
        /// A client tool's result.
        "tool_result" => ToolResult(ToolResultBlock),
        "web_search_tool_result" => WebSearchToolResult(ServerToolResultBlock),
        "web_fetch_tool_result" => WebFetchToolResult(ServerToolResultBlock),
    }
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text(TextBlock { text: text.into(), extra: Extra::new() })
    }

    pub fn kind(&self) -> &str {
        match self {
            ContentBlock::Text(_) => "text",
            ContentBlock::Thinking(_) => "thinking",
            ContentBlock::RedactedThinking(_) => "redacted_thinking",
            ContentBlock::ToolUse(_) => "tool_use",
            ContentBlock::ServerToolUse(_) => "server_tool_use",
            ContentBlock::ToolResult(_) => "tool_result",
            ContentBlock::WebSearchToolResult(_) => "web_search_tool_result",
            ContentBlock::WebFetchToolResult(_) => "web_fetch_tool_result",
            ContentBlock::Other(v) => v.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }

    /// The fields the block doesn't name, where `cache_control` and the like live.
    pub fn extra(&self) -> Option<&Extra> {
        Some(match self {
            ContentBlock::Text(b) => &b.extra,
            ContentBlock::Thinking(b) => &b.extra,
            ContentBlock::RedactedThinking(b) => &b.extra,
            ContentBlock::ToolUse(b) | ContentBlock::ServerToolUse(b) => &b.extra,
            ContentBlock::ToolResult(b) => &b.extra,
            ContentBlock::WebSearchToolResult(b) | ContentBlock::WebFetchToolResult(b) => &b.extra,
            ContentBlock::Other(v) => return v.as_object(),
        })
    }

    pub fn extra_mut(&mut self) -> Option<&mut Extra> {
        Some(match self {
            ContentBlock::Text(b) => &mut b.extra,
            ContentBlock::Thinking(b) => &mut b.extra,
            ContentBlock::RedactedThinking(b) => &mut b.extra,
            ContentBlock::ToolUse(b) | ContentBlock::ServerToolUse(b) => &mut b.extra,
            ContentBlock::ToolResult(b) => &mut b.extra,
            ContentBlock::WebSearchToolResult(b) | ContentBlock::WebFetchToolResult(b) => &mut b.extra,
            ContentBlock::Other(v) => return v.as_object_mut(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub text: String,
    /// Other fields, such as `citations` and `cache_control`.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A thinking block. Its signature must come back unchanged when the turn is replayed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    /// The thinking text (summarised, or empty when the API omits it).
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub signature: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RedactedThinkingBlock {
    /// The encrypted thinking.
    pub data: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A tool call, to a client tool (`tool_use`) or a server tool (`server_tool_use`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolUseBlock {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub input: Value,
    /// Other fields, such as `caller`.
    #[serde(flatten)]
    pub extra: Extra,
}

impl ToolUseBlock {
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        ToolUseBlock { id: id.into(), name: name.into(), input, extra: Extra::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolResultBlock {
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Other fields, such as `cache_control`.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A server tool's result (`web_search_tool_result`, `web_fetch_tool_result`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerToolResultBlock {
    pub tool_use_id: String,
    /// The result as the API sent it: a list of results, a fetched document, or an error object.
    #[serde(default)]
    pub content: Value,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A tool definition: a client tool (`name`, `description`, `input_schema`) or a server tool (`type`, `name`, options).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// A server tool's versioned type, such as `web_search_20250305`. None for a client tool.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A client tool's arguments as JSON Schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// Other fields, such as `max_uses` or `cache_control`.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Tool {
    /// A client tool.
    pub fn custom(name: impl Into<String>, description: impl Into<String>, input_schema: Value) -> Self {
        Tool { kind: None, name: name.into(), description: Some(description.into()), input_schema: Some(input_schema), extra: Extra::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolChoice {
    /// `auto`, `any`, `tool` or `none`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The tool to call, for `tool`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Other fields, such as `disable_parallel_tool_use`.
    #[serde(flatten)]
    pub extra: Extra,
}

impl ToolChoice {
    pub fn auto() -> Self {
        ToolChoice { kind: "auto".into(), name: None, extra: Extra::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(default)]
    pub id: String,
    /// Always `message`.
    #[serde(rename = "type", default = "message_type")]
    pub kind: String,
    /// Always `assistant`.
    #[serde(default = "assistant_role")]
    pub role: Role,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    /// None until a stream's `message_delta`.
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub stop_sequence: Option<String>,
    #[serde(default)]
    pub usage: Usage,
    /// Other fields, such as `container` or `stop_details`.
    #[serde(flatten)]
    pub extra: Extra,
}

fn message_type() -> String {
    "message".into()
}

fn assistant_role() -> Role {
    Role::Assistant
}

impl Response {
    /// A reply holding `content`, for scripted models and tests.
    pub fn new(content: Vec<ContentBlock>, stop_reason: StopReason) -> Self {
        Response {
            id: String::new(),
            kind: message_type(),
            role: Role::Assistant,
            model: String::new(),
            content,
            stop_reason: Some(stop_reason),
            stop_sequence: None,
            usage: Usage::default(),
            extra: Extra::new(),
        }
    }

    pub fn text_reply(text: impl Into<String>) -> Self {
        Response::new(vec![ContentBlock::text(text)], StopReason::EndTurn)
    }

    pub fn tool_calls(calls: Vec<ToolUseBlock>) -> Self {
        Response::new(calls.into_iter().map(ContentBlock::ToolUse).collect(), StopReason::ToolUse)
    }

    /// The reply's text blocks joined together.
    pub fn text(&self) -> String {
        join_text(&self.content)
    }

    /// The client tool calls in the reply.
    pub fn tool_uses(&self) -> impl Iterator<Item = &ToolUseBlock> {
        self.content.iter().filter_map(|b| match b {
            ContentBlock::ToolUse(t) => Some(t),
            _ => None,
        })
    }

    pub fn to_message(&self) -> Message {
        Message::assistant(self.content.clone())
    }
}

fn join_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    StopSequence,
    ToolUse,
    /// The API paused a long server-tool turn; send the reply back to continue.
    PauseTurn,
    /// The model declined (a streaming classifier stopped it).
    Refusal,
    ModelContextWindowExceeded,
    Other(String),
}

impl StopReason {
    /// The API's name for it.
    pub fn as_str(&self) -> &str {
        match self {
            StopReason::EndTurn => "end_turn",
            StopReason::MaxTokens => "max_tokens",
            StopReason::StopSequence => "stop_sequence",
            StopReason::ToolUse => "tool_use",
            StopReason::PauseTurn => "pause_turn",
            StopReason::Refusal => "refusal",
            StopReason::ModelContextWindowExceeded => "model_context_window_exceeded",
            StopReason::Other(s) => s,
        }
    }

    /// Inspect's `StopReason` for it, as Inspect's Anthropic provider maps it (`refusal` counts as `content_filter`).
    pub fn inspect(&self) -> &'static str {
        match self {
            StopReason::EndTurn | StopReason::StopSequence => "stop",
            StopReason::ToolUse => "tool_calls",
            StopReason::MaxTokens => "max_tokens",
            StopReason::Refusal => "content_filter",
            _ => "unknown",
        }
    }
}

impl From<&str> for StopReason {
    fn from(s: &str) -> Self {
        match s {
            "end_turn" => StopReason::EndTurn,
            "max_tokens" => StopReason::MaxTokens,
            "stop_sequence" => StopReason::StopSequence,
            "tool_use" => StopReason::ToolUse,
            "pause_turn" => StopReason::PauseTurn,
            "refusal" => StopReason::Refusal,
            "model_context_window_exceeded" => StopReason::ModelContextWindowExceeded,
            other => StopReason::Other(other.to_owned()),
        }
    }
}

impl Serialize for StopReason {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StopReason {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(StopReason::from(String::deserialize(d)?.as_str()))
    }
}

/// A count the API sent as `null` reads as 0 (or None) and is written back as `null`, kept in `extra`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// Input tokens not read from or written to the cache.
    pub input_tokens: u64,
    /// Output tokens, thinking included.
    pub output_tokens: u64,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    /// Other fields, such as `server_tool_use` and `service_tier`, and counts sent as something other than a number.
    pub extra: Extra,
}

const USAGE_COUNTS: [&str; 4] = ["input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"];

impl Serialize for Usage {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        let counts = [
            (USAGE_COUNTS[0], Some(self.input_tokens).filter(|n| *n != 0 || !self.extra.contains_key(USAGE_COUNTS[0]))),
            (USAGE_COUNTS[1], Some(self.output_tokens).filter(|n| *n != 0 || !self.extra.contains_key(USAGE_COUNTS[1]))),
            (USAGE_COUNTS[2], self.cache_creation_input_tokens),
            (USAGE_COUNTS[3], self.cache_read_input_tokens),
        ];
        for (key, count) in counts {
            match (count, self.extra.get(key)) {
                (Some(n), _) => map.insert(key.to_owned(), n.into()),
                (None, Some(sent)) => map.insert(key.to_owned(), sent.clone()),
                (None, None) => None,
            };
        }
        for (key, value) in &self.extra {
            if !USAGE_COUNTS.contains(&key.as_str()) {
                map.insert(key.clone(), value.clone());
            }
        }
        map.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Usage {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut extra = Map::deserialize(d)?;
        let mut take = |key: &str| {
            let n = extra.get(key).and_then(Value::as_u64)?;
            extra.remove(key);
            Some(n)
        };
        Ok(Usage {
            input_tokens: take(USAGE_COUNTS[0]).unwrap_or(0),
            output_tokens: take(USAGE_COUNTS[1]).unwrap_or(0),
            cache_creation_input_tokens: take(USAGE_COUNTS[2]),
            cache_read_input_tokens: take(USAGE_COUNTS[3]),
            extra,
        })
    }
}

impl Usage {
    /// Every token counted: input, output and both cache counts (Inspect's `total_tokens`).
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_creation_input_tokens.unwrap_or(0) + self.cache_read_input_tokens.unwrap_or(0)
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        for (mine, theirs) in [(&mut self.cache_creation_input_tokens, other.cache_creation_input_tokens), (&mut self.cache_read_input_tokens, other.cache_read_input_tokens)] {
            if let Some(n) = theirs {
                *mine = Some(mine.unwrap_or(0) + n);
            }
        }
    }
}

/// The body of an API error: `{"type": "error", "error": {"type": ..., "message": ...}}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    /// The error's type, such as `overloaded_error`.
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub message: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_blocks_round_trip() {
        let raw = json!({"type": "container_upload", "file_id": "f_1", "cache_control": {"type": "ephemeral"}});
        let block: ContentBlock = serde_json::from_value(raw.clone()).unwrap();
        assert!(matches!(block, ContentBlock::Other(_)));
        assert_eq!(serde_json::to_value(&block).unwrap(), raw);
    }

    #[test]
    fn known_blocks_keep_extra_fields_and_put_type_first() {
        let raw = json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {"query": "q"}, "caller": {"type": "direct"}});
        let block: ContentBlock = serde_json::from_value(raw.clone()).unwrap();
        let ContentBlock::ServerToolUse(call) = &block else { panic!("{block:?}") };
        assert_eq!(call.extra["caller"], json!({"type": "direct"}));
        assert_eq!(serde_json::to_value(&block).unwrap(), raw);
        assert!(serde_json::to_string(&block).unwrap().starts_with(r#"{"type":"server_tool_use""#));
    }

    #[test]
    fn a_malformed_known_block_is_an_error() {
        assert!(serde_json::from_value::<ContentBlock>(json!({"type": "tool_use", "name": "x"})).is_err());
    }

    #[test]
    fn requests_pass_unknown_fields_through() {
        let raw = json!({
            "model": "claude-opus-5-5", "max_tokens": 128000,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [], "output_config": {"effort": "medium"}, "stream": true,
            "metadata": {"user_id": "u"},
        });
        let req: Request = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(req.tools, Some(vec![]));
        assert_eq!(req.extra["output_config"], json!({"effort": "medium"}));
        assert_eq!(serde_json::to_value(&req).unwrap(), raw);
    }

    #[test]
    fn stop_reasons_map_to_inspect() {
        assert_eq!(StopReason::from("end_turn").inspect(), "stop");
        assert_eq!(StopReason::from("refusal").inspect(), "content_filter");
        assert_eq!(StopReason::from("pause_turn").inspect(), "unknown");
        assert_eq!(serde_json::to_value(StopReason::from("brand_new")).unwrap(), json!("brand_new"));
    }

    #[test]
    fn native_web_tool_blocks_parse() {
        let fixture: Value = serde_json::from_str(include_str!("../../../tests/fixtures/anthropic_native_web_tools.json")).unwrap();
        let content = fixture["content"].clone();
        let blocks: Vec<ContentBlock> = serde_json::from_value(content.clone()).unwrap();
        let kinds: Vec<&str> = blocks.iter().map(ContentBlock::kind).collect();
        assert!(kinds.contains(&"web_search_tool_result"), "{kinds:?}");
        assert!(kinds.contains(&"web_fetch_tool_result"), "{kinds:?}");
        assert!(blocks.iter().all(|b| !matches!(b, ContentBlock::Other(_))), "{kinds:?}");
        assert_eq!(serde_json::to_value(&blocks).unwrap(), content);
    }

    #[test]
    fn null_usage_counts_round_trip() {
        let raw = json!({"input_tokens": null, "output_tokens": 2, "cache_creation_input_tokens": null, "cache_read_input_tokens": 0, "service_tier": "standard"});
        let usage: Usage = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens, usage.cache_creation_input_tokens, usage.cache_read_input_tokens), (0, 2, None, Some(0)));
        assert_eq!(serde_json::to_value(&usage).unwrap(), raw);
        let absent = json!({"input_tokens": 1, "output_tokens": 2});
        assert_eq!(serde_json::to_value(serde_json::from_value::<Usage>(absent.clone()).unwrap()).unwrap(), absent);
        let mut set = usage;
        set.input_tokens = 5;
        set.cache_creation_input_tokens = Some(4);
        assert_eq!(serde_json::to_value(&set).unwrap()["input_tokens"], 5, "a count set since wins over the null");
        assert_eq!(serde_json::to_value(&set).unwrap()["cache_creation_input_tokens"], 4);
    }
}
