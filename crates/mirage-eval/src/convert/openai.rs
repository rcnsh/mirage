//! An OpenAI reply as Inspect records it, and an Inspect assistant message as the reply it was.
//!
//! A reply from the Responses API is a list of output items (`mirage_model::openai`), and the next request must
//! carry each back as it came: its id, its `phase`, a reasoning item's encrypted content, the order they stood
//! in. Within one tool loop the client's blocks do that. A chat's next turn and a log don't have the blocks,
//! only the message recorded here, so the message keeps both:
//!
//! - **What Inspect's own Responses provider records** (`_openai_responses.py`, inspect-ai 0.3.297), so the log
//!   reads in Inspect View as one Inspect wrote, and Inspect can send it on: a `message` item is a text part per
//!   content part, its `internal` holding `message_id` and `message_phase`, a declined part marked `refusal`; a
//!   `reasoning` item is a reasoning part whose `reasoning` is the encrypted content, `signature` the item's id
//!   and `summary` its summary, `redacted` since nothing in it reads; a `function_call` is a tool call (`web.run`,
//!   the call id, the arguments).
//! - **The items themselves**, in the message's metadata under [`OUTPUT`], in order, each as the API sent it
//!   but for a reasoning item's encrypted content, which the reasoning part already holds and is by far the
//!   largest thing in a reply. Inspect keeps a call's item in memory for the length of a sample and nothing
//!   else beyond its fields; mirage rebuilds a history long after, from a chat file.
//!
//! Going back ([`assistant_blocks`]), the items are used while they still say what the message's own fields
//! say, as a block keeps its item only while it does (`mirage_model::openai`). A message without them (one
//! Inspect wrote, one edited since, a promoted eval's history, which is text) is rebuilt from its fields the way
//! Inspect's provider sends one: the parts in order, then the calls.

use mirage_inspect::{AssistantMessage, Content, ContentReasoning, ContentText, MessageContent, ToolCall, short_uuid};
use mirage_model::openai::{ITEM, block};
use mirage_model::types::ThinkingBlock;
use mirage_model::{ContentBlock, Response, ToolUseBlock};
use serde_json::{Map, Value, json};

/// The key an assistant message's metadata keeps its reply's output items under.
pub const OUTPUT: &str = "openai_output";

/// Inspect's keys in a text part's `internal`: the `message` item's id and its phase.
const MESSAGE_ID: &str = "message_id";
const MESSAGE_PHASE: &str = "message_phase";
/// Inspect's key in a reasoning part's `internal`, for the encrypted content of reasoning that also reads.
const REASONING_ENCRYPTED_CONTENT: &str = "reasoning_encrypted_content";
const INTERNAL: &str = "internal";
const ENCRYPTED: &str = "encrypted_content";

/// The assistant message Inspect records for a reply from the Responses API.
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

/// A call's arguments as a message records them: an object, which is all Inspect's tool call holds. A model
/// can write arguments that are JSON of another kind (a list, a string, `null`); those are recorded as none,
/// and only the call's kept item has them. What a message's fields say about a call is read through this too
/// ([`said`]), so such an item still agrees with its record and is sent back as it came.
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

/// A reasoning item without its encrypted content, which the reasoning part holds.
fn without_encrypted(mut item: Value) -> Value {
    if item["type"] == "reasoning"
        && item[ENCRYPTED].is_string()
        && let Some(fields) = item.as_object_mut()
    {
        fields.shift_remove(ENCRYPTED);
    }
    item
}

/// A `message` item's content as text parts, each carrying the item's id and phase.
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

/// The encrypted content a reasoning part holds, wherever [`reasoning_part`] put it.
fn encrypted(part: &ContentReasoning) -> Option<&str> {
    if part.redacted { Some(part.reasoning.as_str()) } else { part.extra.get(INTERNAL).and_then(|internal| internal[REASONING_ENCRYPTED_CONTENT].as_str()) }
}

/// An assistant message as the blocks of the reply it records: the items it kept, each as the API sent it,
/// or its own fields where it kept none or no longer says what they say.
pub(super) fn assistant_blocks(message: &AssistantMessage) -> Vec<ContentBlock> {
    let fields = from_fields(message);
    match from_items(message) {
        Some(items) if said(&items) == said(&fields) => items,
        _ => fields,
    }
}

/// The message's parts, a string as one text part.
fn parts(message: &AssistantMessage) -> Vec<Content> {
    match &message.content {
        MessageContent::Text(text) => vec![Content::text(text.clone())],
        MessageContent::Parts(parts) => parts.clone(),
    }
}

/// The blocks of the items the message kept, each reasoning item given back the encrypted content its part
/// holds. None when it kept none, or holds fewer reasoning parts than they need.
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
            Content::Image(_) | Content::Other(_) => blocks.extend(pending.take().and_then(PendingMessage::block)),
        }
    }
    blocks.extend(pending.and_then(PendingMessage::block));
    let calls = message.tool_calls.iter().flatten();
    blocks.extend(calls.map(|call| ContentBlock::ToolUse(ToolUseBlock::new(call.id.clone(), call.function.clone(), Value::Object(call.arguments.clone())))));
    blocks
}

/// The text parts of one `message` item, gathered until a part of another item (or none) follows.
struct PendingMessage {
    /// The item's id and phase, null where a part names none.
    of: (Value, Value),
    text: String,
    content: Vec<Value>,
}

impl PendingMessage {
    /// The text as a block: with its item when the parts named one, and alone otherwise, which the client
    /// writes as a new message. Nothing for no text at all.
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
    /// Each reasoning item's encrypted content.
    reasoning: Vec<Option<String>>,
    /// Each call's id, name and arguments, the arguments as a message records them.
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
