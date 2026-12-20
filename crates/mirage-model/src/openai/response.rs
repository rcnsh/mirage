//! A Responses API response as a Messages-shaped reply.

use serde_json::{Map, Value, json};

use super::ITEM;
use crate::error::Error;
use crate::types::{ContentBlock, Extra, PROVIDER_METADATA, Response, Role, StopReason, TextBlock, ThinkingBlock, ToolUseBlock, Usage};

/// The reply a response object holds: the body of a call that wasn't streamed, or the `response` of a stream's
/// last event. `request_model` names the model where the response doesn't. A `failed` response and one the
/// output filter stopped are errors.
pub fn reply(response: &Value, request_model: &str) -> Result<Response, Error> {
    let usage = usage(&response["usage"]);
    let status = response["status"].as_str().unwrap_or_default();
    let reason = response["incomplete_details"]["reason"].as_str();
    let stopped = match (status, reason) {
        ("completed", _) => None,
        ("incomplete", Some("content_filter")) => {
            let written = |block: &ContentBlock| matches!(block, ContentBlock::Text(_) | ContentBlock::Thinking(_));
            let partial = response["output"].as_array().into_iter().flatten().map(block).filter(written).collect();
            return Err(Error::ContentFiltered { message: "Response incomplete: content_filter".into(), usage: Some(Box::new(usage)), partial });
        }
        ("incomplete", Some("max_output_tokens")) => Some(StopReason::MaxTokens),
        ("incomplete", reason) => Some(StopReason::Other(reason.unwrap_or("incomplete").to_owned())),
        ("failed", _) => return Err(failure(&response["error"])),
        (other, _) => return Err(Error::Stream(format!("the response ended {other:?}, not completed"))),
    };
    let content: Vec<ContentBlock> = response["output"].as_array().into_iter().flatten().map(block).collect();
    let called = content.iter().any(|block| matches!(block, ContentBlock::ToolUse(_)));
    let mut extra = Extra::new();
    if !response["incomplete_details"].is_null() {
        extra.insert("incomplete_details".into(), response["incomplete_details"].clone());
    }
    if !response[PROVIDER_METADATA].is_null() {
        extra.insert(PROVIDER_METADATA.into(), response[PROVIDER_METADATA].clone());
    }
    Ok(Response {
        id: response["id"].as_str().unwrap_or_default().to_owned(),
        kind: "message".into(),
        role: Role::Assistant,
        model: response["model"].as_str().unwrap_or(request_model).to_owned(),
        content,
        stop_reason: Some(stopped.unwrap_or(if called { StopReason::ToolUse } else { StopReason::EndTurn })),
        stop_sequence: None,
        usage,
        extra,
    })
}

/// One output item as a content block: what [`reply`] makes of each of a response's items, and what gives an
/// item kept elsewhere (a log, a chat file) its block again.
pub fn block(item: &Value) -> ContentBlock {
    let kept = || Map::from_iter([(ITEM.to_owned(), item.clone())]);
    match item["type"].as_str() {
        Some("message") => ContentBlock::Text(TextBlock { text: message_text(item), extra: kept() }),
        Some("function_call") => {
            let name = item["name"].as_str().unwrap_or_default();
            let name = item["namespace"].as_str().map_or_else(|| name.to_owned(), |namespace| format!("{namespace}.{name}"));
            // Arguments cut off by the token limit don't parse; the stop reason says why they are empty.
            let input = item["arguments"].as_str().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_else(|| json!({}));
            ContentBlock::ToolUse(ToolUseBlock { id: item["call_id"].as_str().unwrap_or_default().to_owned(), name, input, extra: kept() })
        }
        Some("reasoning") => ContentBlock::Thinking(ThinkingBlock { thinking: parts_text(&item["summary"], &["text"], "\n\n"), signature: item.to_string(), extra: Extra::new() }),
        _ => ContentBlock::Other(item.clone()),
    }
}

/// A `message` item's text: its `output_text` parts and, where the model declined, its `refusal` parts.
pub(super) fn message_text(item: &Value) -> String {
    parts_text(&item["content"], &["text", "refusal"], "")
}

fn parts_text(parts: &Value, keys: &[&str], between: &str) -> String {
    let text = |part: &Value| keys.iter().find_map(|key| part[*key].as_str().map(str::to_owned));
    parts.as_array().into_iter().flatten().filter_map(text).collect::<Vec<_>>().join(between)
}

fn usage(raw: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    let cached = count(&raw["input_tokens_details"]["cached_tokens"]);
    let written = count(&raw["input_tokens_details"]["cache_write_tokens"]);
    let reasoning = count(&raw["output_tokens_details"]["reasoning_tokens"]);
    let mut extra = Extra::new();
    if reasoning > 0 {
        extra.insert("output_tokens_details".into(), json!({"thinking_tokens": reasoning}));
    }
    Usage {
        input_tokens: count(&raw["input_tokens"]).saturating_sub(cached + written),
        output_tokens: count(&raw["output_tokens"]),
        cache_creation_input_tokens: (written > 0).then_some(written),
        cache_read_input_tokens: (cached > 0).then_some(cached),
        extra,
    }
}

/// An error the API reports inside a 200: a `failed` response's `error`, or an `error` event mid-stream (`error`
/// is whichever object holds its `code` and `message`). Its code stands for a status, which decides whether the
/// call is tried again: `rate_limit_exceeded` and `server_error` are, as Inspect retries them, and anything
/// else (a policy block, a bad request) stops. An error with no code is known by its `type`
/// (`invalid_request_error`), a code that is a status (`429`, as a number or in a string) is the status
/// itself whatever else the error says, and one that says nothing about itself is taken for the server's.
pub(super) fn failure(error: &Value) -> Error {
    // An `error` event's own `type` is `error`, which says nothing.
    let kind = error["type"].as_str().filter(|kind| *kind != "error");
    let written = error["code"].as_str();
    let number = error["code"].as_u64().or_else(|| written?.parse().ok()).and_then(|code| u16::try_from(code).ok()).filter(|code| (400..600).contains(code));
    // A code that is a status names nothing, so the error's type is its name.
    let named = written.filter(|_| number.is_none()).or(kind);
    let code = named.unwrap_or(if number.is_some() { "error" } else { "server_error" });
    let status = match (code, number) {
        (_, Some(status)) => status,
        ("rate_limit_exceeded", _) => 429,
        ("server_error", _) => 500,
        _ => 400,
    };
    let message = error["message"].as_str().unwrap_or_default().to_owned();
    Error::Api { status, kind: code.to_owned(), message, body: error.to_string(), retry_after: None, should_retry: None }
}
