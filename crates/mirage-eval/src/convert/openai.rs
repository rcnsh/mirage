//! An OpenAI reply as Inspect's own Responses provider (inspect-ai 0.3.297) records it, with the reply's output items
//! kept under [`OUTPUT`]; and an Inspect assistant message back as the reply it was (`assistant_blocks`): the kept
//! items while they still say what the message's fields say, else its fields as Inspect's provider sends them.

use mirage_inspect::{AssistantMessage, Content, ContentReasoning, ContentText, MessageContent, ToolCall, short_uuid};
use mirage_model::openai::{ITEM, block};
use mirage_model::types::ThinkingBlock;
use mirage_model::{ContentBlock, Response, ToolUseBlock};
use serde_json::{Map, Value, json};

pub const OUTPUT: &str = "openai_output";

/// Inspect's keys in a text part's `internal`: the `message` item's id and its phase.
const MESSAGE_ID: &str = "message_id";
const MESSAGE_PHASE: &str = "message_phase";
/// Inspect's key in a reasoning part's `internal`, for the encrypted content of reasoning that also reads.
const REASONING_ENCRYPTED_CONTENT: &str = "reasoning_encrypted_content";
const INTERNAL: &str = "internal";
const ENCRYPTED: &str = "encrypted_content";

pub(super) fn assistant_message(response: &Response) -> AssistantMessage {
    let mut content = Vec::new();
    let mut calls: Option<Vec<ToolCall>> = None;
    // The reply's items, while every block has the one it came from: a reply that isn't the API's (a scripted
    // one) is recorded by its fields alone.
    let mut output = Some(Vec::new());
    for block in &response.content {
        let item = item_of(block);
        match (block, &item) {
            (ContentBlock::Text(_), Some(item)) => content.extend(text_parts(item)),
            (ContentBlock::Text(text), None) => content.push(Content::text(text.text.clone())),
            (ContentBlock::Thinking(_), Some(item)) => content.push(Content::Reasoning(reasoning_part(item))),
            (ContentBlock::ToolUse(call), _) => calls.get_or_insert_with(Vec::new).push(ToolCall::new(call.id.clone(), call.name.clone(), recorded_arguments(&call.input))),
            // Another provider's thinking, or an item Inspect has no part for: only the items keep it.
            _ => {}
        }
        output = output.zip(item).map(|(mut output, item)| {
            output.push(without_encrypted(item));
            output
        });
    }
    let metadata = output.filter(|items| !items.is_empty()).map(|items| Map::from_iter([(OUTPUT.to_owned(), Value::Array(items))]));
    AssistantMessage {
        id: Some(short_uuid()),
        content: MessageContent::Parts(content),
        source: Some("generate".into()),
        metadata,
        tool_calls: calls,
        model: Some(response.model.clone()),
        ..Default::default()
    }
}

/// Inspect's tool call holds only an object, so arguments that are JSON of another kind are recorded as none and only
/// the call's kept item has them. [`said`] reads calls through this too, so such an item still agrees with its record.
fn recorded_arguments(input: &Value) -> Map<String, Value> {
    input.as_object().cloned().unwrap_or_default()
}

/// The output item a block came from: the one a text or call block keeps, the one a thinking block's signature
/// is, an unmodelled item itself. None for a block that isn't this API's.
fn item_of(block: &ContentBlock) -> Option<Value> {
    let kept = |extra: &Map<String, Value>, kind: &str| extra.get(ITEM).filter(|item| item["type"] == kind).cloned();
    match block {
        ContentBlock::Text(text) => kept(&text.extra, "message"),
        ContentBlock::ToolUse(call) => kept(&call.extra, "function_call"),
        ContentBlock::Thinking(thinking) => serde_json::from_str::<Value>(&thinking.signature).ok().filter(|item| item["type"] == "reasoning"),
        ContentBlock::Other(item) => Some(item.clone()),
        _ => None,
    }
}

fn without_encrypted(mut item: Value) -> Value {
    if item["type"] == "reasoning"
        && item[ENCRYPTED].is_string()
        && let Some(fields) = item.as_object_mut()
    {
        fields.shift_remove(ENCRYPTED);
    }
    item
}

fn text_parts(item: &Value) -> Vec<Content> {
    let mut internal = Map::from_iter([(MESSAGE_ID.to_owned(), item["id"].clone())]);
    if let Some(phase) = item["phase"].as_str() {
        internal.insert(MESSAGE_PHASE.into(), phase.into());
    }
    let extra = Map::from_iter([(INTERNAL.to_owned(), Value::Object(internal))]);
    let part = |part: &Value| match part["refusal"].as_str() {
        Some(declined) => Some(ContentText { text: declined.to_owned(), refusal: Some(true), extra: extra.clone() }),
        None => part["text"].as_str().map(|text| ContentText { text: text.to_owned(), refusal: None, extra: extra.clone() }),
    };
    item["content"].as_array().into_iter().flatten().filter_map(part).map(Content::Text).collect()
}

/// A `reasoning` item as Inspect's `reasoning_from_responses_reasoning` records it. Almost always the item
/// has a summary (or none) and encrypted content: the part is redacted, its `reasoning` the encrypted content.
/// An item whose reasoning reads (`content`, which OpenAI's own models don't send) is that text, with the
/// encrypted content as the reasoning when there is no summary and in `internal` when there is.
fn reasoning_part(item: &Value) -> ContentReasoning {
    let joined = |parts: &Value, between: &str| {
        let texts: Vec<&str> = parts.as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect();
        (!texts.is_empty()).then(|| texts.join(between))
    };
    let (readable, summary) = (joined(&item["content"], "\n"), joined(&item["summary"], "\n\n"));
    let encrypted = item[ENCRYPTED].as_str().map(str::to_owned);
    let signature = item["id"].as_str().map(str::to_owned);
    match (readable, summary, encrypted) {
        (Some(readable), None, Some(encrypted)) => ContentReasoning { reasoning: encrypted, summary: Some(readable), signature, redacted: true, ..Default::default() },
        (Some(readable), summary, encrypted) => {
            let stashed = encrypted.filter(|_| summary.is_some()).map(|encrypted| json!({REASONING_ENCRYPTED_CONTENT: encrypted}));
            ContentReasoning { reasoning: readable, summary, signature, redacted: false, extra: stashed.into_iter().map(|internal| (INTERNAL.to_owned(), internal)).collect() }
        }
        (None, summary, encrypted) => ContentReasoning { redacted: encrypted.is_some(), reasoning: encrypted.unwrap_or_default(), summary, signature, ..Default::default() },
    }
}

fn encrypted(part: &ContentReasoning) -> Option<&str> {
    if part.redacted { Some(part.reasoning.as_str()) } else { part.extra.get(INTERNAL).and_then(|internal| internal[REASONING_ENCRYPTED_CONTENT].as_str()) }
}

pub(super) fn assistant_blocks(message: &AssistantMessage) -> Vec<ContentBlock> {
    let fields = from_fields(message);
    match from_items(message) {
        Some(items) if said(&items) == said(&fields) => items,
        _ => fields,
    }
}

fn parts(message: &AssistantMessage) -> Vec<Content> {
    match &message.content {
        MessageContent::Text(text) => vec![Content::text(text.clone())],
        MessageContent::Parts(parts) => parts.clone(),
    }
}

/// None when the message kept no items, or holds fewer reasoning parts than they need.
fn from_items(message: &AssistantMessage) -> Option<Vec<ContentBlock>> {
    let items = message.metadata.as_ref()?.get(OUTPUT)?.as_array()?;
    let parts = parts(message);
    let mut reasoning = parts.iter().filter_map(|part| match part {
        Content::Reasoning(part) => Some(part),
        _ => None,
    });
    let mut blocks = Vec::with_capacity(items.len());
    for item in items {
        let mut item = item.clone();
        if item["type"] == "reasoning"
            && let Some(encrypted) = encrypted(reasoning.next()?)
        {
            item[ENCRYPTED] = encrypted.into();
        }
        blocks.push(block(&item));
    }
    Some(blocks)
}

/// The blocks the message's own fields make, as Inspect's provider sends an assistant message
/// (`_openai_input_items_from_chat_message_assistant`): each reasoning part as a reasoning item, consecutive
/// text parts of one `message` item as that item again, then the calls.
fn from_fields(message: &AssistantMessage) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    let mut pending: Option<PendingMessage> = None;
    for part in parts(message) {
        match part {
            Content::Text(text) => {
                let internal = text.extra.get(INTERNAL);
                let of = (internal.map(|i| i[MESSAGE_ID].clone()).unwrap_or_default(), internal.map(|i| i[MESSAGE_PHASE].clone()).unwrap_or_default());
                if pending.as_ref().is_some_and(|message| message.of != of) {
                    blocks.extend(pending.take().and_then(PendingMessage::block));
                }
                let pending = pending.get_or_insert_with(|| PendingMessage { of, text: String::new(), content: Vec::new() });
                pending.content.push(match text.refusal {
                    Some(true) => json!({"type": "refusal", "refusal": text.text}),
                    _ => json!({"type": "output_text", "text": text.text, "annotations": [], "logprobs": []}),
                });
                pending.text.push_str(&text.text);
            }
            Content::Reasoning(reasoning) => {
                blocks.extend(pending.take().and_then(PendingMessage::block));
                blocks.push(reasoning_block(&reasoning));
            }
            Content::Image(_) | Content::Document(_) | Content::Other(_) => blocks.extend(pending.take().and_then(PendingMessage::block)),
        }
    }
    blocks.extend(pending.and_then(PendingMessage::block));
    let calls = message.tool_calls.iter().flatten();
    blocks.extend(calls.map(|call| ContentBlock::ToolUse(ToolUseBlock::new(call.id.clone(), call.function.clone(), Value::Object(call.arguments.clone())))));
    blocks
}

/// The text parts of one `message` item, gathered until a part of another item (or none) follows.
struct PendingMessage {
    /// Null where a part names none.
    of: (Value, Value),
    text: String,
    content: Vec<Value>,
}

impl PendingMessage {
    /// Without an item, the client writes the block as a new message.
    fn block(self) -> Option<ContentBlock> {
        let (id, phase) = self.of;
        let mut extra = Map::new();
        if !id.is_null() || !phase.is_null() {
            let mut item = json!({"type": "message", "role": "assistant", "status": "completed", "content": self.content});
            for (key, value) in [("id", id), ("phase", phase)] {
                if !value.is_null() {
                    item[key] = value;
                }
            }
            extra.insert(ITEM.to_owned(), item);
        } else if self.text.is_empty() {
            return None;
        }
        Some(ContentBlock::Text(mirage_model::types::TextBlock { text: self.text, extra }))
    }
}

/// A reasoning part as the thinking block of the reasoning item it records. The client sends it only when it
/// carries encrypted content, which is all the API can read back.
fn reasoning_block(part: &ContentReasoning) -> ContentBlock {
    let summary = part.summary.as_deref().filter(|summary| !summary.is_empty());
    let mut item = json!({"type": "reasoning", "summary": summary.map(|text| json!({"type": "summary_text", "text": text})).into_iter().collect::<Vec<_>>()});
    if let Some(id) = &part.signature {
        item["id"] = id.as_str().into();
    }
    if let Some(encrypted) = encrypted(part) {
        item[ENCRYPTED] = encrypted.into();
    }
    ContentBlock::Thinking(ThinkingBlock { thinking: summary.unwrap_or_default().to_owned(), signature: item.to_string(), ..Default::default() })
}

/// What blocks say, whichever items they are written as, as far as a message's fields can say it.
#[derive(Default, PartialEq)]
struct Said<'a> {
    text: String,
    reasoning: Vec<Option<String>>,
    /// The arguments as a message records them.
    calls: Vec<(&'a str, &'a str, Map<String, Value>)>,
}

fn said(blocks: &[ContentBlock]) -> Said<'_> {
    let mut said = Said::default();
    for block in blocks {
        match block {
            ContentBlock::Text(part) => said.text.push_str(&part.text),
            ContentBlock::Thinking(thinking) => said.reasoning.push(serde_json::from_str::<Value>(&thinking.signature).ok().and_then(|item| item[ENCRYPTED].as_str().map(str::to_owned))),
            ContentBlock::ToolUse(call) => said.calls.push((call.id.as_str(), call.name.as_str(), recorded_arguments(&call.input))),
            _ => {}
        }
    }
    said
}
