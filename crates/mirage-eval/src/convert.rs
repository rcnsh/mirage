//! Messages API replies as Inspect records them: what `inspect_ai`'s Anthropic provider (0.3.297) builds from a
//! reply (`model_output_from_message`), and what its tool loop records for each tool result.

use std::collections::HashMap;

use mirage_inspect::{
    AssistantMessage, ChatCompletionChoice, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ModelOutput, ModelUsage, StopReason, ToolCall, ToolCallError, ToolMessage, short_uuid,
};
use mirage_model::{CONTENT_FILTER_REFUSAL, ContentBlock, Message, Response, Role, Usage};
use serde_json::{Map, Value};

/// Fields of a reply the Anthropic SDK models itself; every other top-level field lands in Inspect's
/// `metadata.extra_body`.
const SDK_FIELDS: [&str; 3] = ["container", "diagnostics", "stop_details"];

/// Inspect's `ModelUsage` for one reply: cache reads and writes kept apart, `total_tokens` counting all four,
/// and `reasoning_tokens` from `output_tokens_details.thinking_tokens` when the API reports more than zero.
pub fn usage(usage: &Usage) -> ModelUsage {
    let reasoning = usage.extra.get("output_tokens_details").and_then(|d| d.get("thinking_tokens")).and_then(Value::as_u64).filter(|n| *n > 0);
    ModelUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.total(),
        input_tokens_cache_write: usage.cache_creation_input_tokens,
        input_tokens_cache_read: usage.cache_read_input_tokens,
        reasoning_tokens: reasoning,
        ..Default::default()
    }
}

/// The stop reason Inspect records for a reply (`message_stop_reason`).
pub fn stop_reason(response: &Response) -> StopReason {
    match response.stop_reason.as_ref().map(|r| r.inspect()) {
        Some("stop") => StopReason::Stop,
        Some("tool_calls") => StopReason::ToolCalls,
        Some("max_tokens") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::ContentFilter,
        _ => StopReason::Unknown,
    }
}

/// A reply's `stop_details` as Inspect records them (`message_stop_details`, then `collect_stop_details`): the
/// category also listed in `categories`, an explanation made from the category when the API gave none, and
/// nothing when there is neither a category nor an explanation.
fn stop_details(details: Option<&Value>) -> Option<Value> {
    let details = details?.as_object()?;
    let text = |k: &str| details.get(k).and_then(Value::as_str).map(str::to_owned);
    let category = text("category");
    let explanation = text("explanation").or_else(|| category.as_ref().map(|c| format!("Content filtered: {c}")));
    explanation.as_ref()?;
    let categories: Vec<Value> = category.iter().map(|c| serde_json::json!({"category": c})).collect();
    let out = serde_json::json!({"type": text("type"), "category": category, "explanation": explanation, "categories": categories});
    // Inspect writes the details without their unset fields.
    Some(Value::Object(out.as_object()?.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect()))
}

/// The assistant message Inspect records for a reply. Content is always a list: thinking becomes a redacted
/// reasoning part holding the signature (its summary is the thinking text), redacted thinking a redacted part
/// holding the data, and text a text part; client tool calls become `tool_calls`. With tools in the request,
/// `<result>` tags are stripped from text, as Inspect does. Server tool blocks are left out (mirage serves its
/// tools on the client).
pub fn assistant_message(response: &Response, has_tools: bool) -> AssistantMessage {
    let mut content = Vec::new();
    let mut calls: Option<Vec<ToolCall>> = None;
    for block in &response.content {
        match block {
            ContentBlock::Text(t) => {
                let text = if has_tools { t.text.replace("<result>", "").replace("</result>", "") } else { t.text.clone() };
                content.push(Content::Text(ContentText { text, ..Default::default() }));
            }
            ContentBlock::Thinking(t) => content.push(Content::Reasoning(ContentReasoning { reasoning: t.signature.clone(), summary: Some(t.thinking.clone()), redacted: true, ..Default::default() })),
            ContentBlock::RedactedThinking(t) => content.push(Content::Reasoning(ContentReasoning { reasoning: t.data.clone(), redacted: true, ..Default::default() })),
            ContentBlock::ToolUse(call) => {
                let arguments = call.input.as_object().cloned().unwrap_or_default();
                calls.get_or_insert_with(Vec::new).push(ToolCall::new(call.id.clone(), call.name.clone(), arguments));
            }
            _ => {}
        }
    }
    AssistantMessage { id: Some(short_uuid()), content: MessageContent::Parts(content), source: Some("generate".into()), tool_calls: calls, model: Some(response.model.clone()), ..Default::default() }
}

/// Inspect's `ModelOutput` for a reply whose assistant message is `message` (from [`assistant_message`]), the
/// call having taken `time` seconds: usage, `input_context_tokens`, `response_id`, and the reply's undeclared
/// fields under `metadata.extra_body`.
pub fn model_output(response: &Response, message: AssistantMessage, time: Option<f64>) -> ModelOutput {
    let mut choice = ChatCompletionChoice { message, stop_reason: stop_reason(response), extra: Map::new() };
    if let Some(details) = stop_details(response.extra.get("stop_details")) {
        choice.extra.insert("stop_details".into(), details);
    }
    let extra_body: Map<String, Value> = response.extra.iter().filter(|(k, _)| !SDK_FIELDS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    let usage = usage(&response.usage);
    let context = usage.input_tokens + usage.input_tokens_cache_write.unwrap_or(0) + usage.input_tokens_cache_read.unwrap_or(0);
    let mut output = ModelOutput {
        model: response.model.clone(),
        completion: choice.message.content.text(),
        choices: vec![choice],
        usage: Some(usage),
        time,
        metadata: (!extra_body.is_empty()).then(|| Map::from_iter([("extra_body".to_owned(), Value::Object(extra_body))])),
        ..Default::default()
    };
    output.extra.insert("input_context_tokens".into(), context.into());
    output.extra.insert("response_id".into(), response.id.clone().into());
    output
}

/// What Inspect records when the provider's output filter blocks a reply (`handle_bad_request`): its stock
/// refusal as a plain-string assistant message from `model` (the API model id), stop reason `content_filter`,
/// and the API's message, lowercased, as the output's `error`.
pub fn content_filtered_output(model: &str, api_message: &str) -> ModelOutput {
    let message =
        AssistantMessage { id: Some(short_uuid()), content: MessageContent::Text(CONTENT_FILTER_REFUSAL.into()), source: Some("generate".into()), model: Some(model.to_owned()), ..Default::default() };
    let mut output = ModelOutput::from_message(message, StopReason::ContentFilter);
    output.error = Some(api_message.to_lowercase());
    output
}

/// The tool messages Inspect records for the tool results in `results` (a user message of `tool_result`
/// blocks), answering the calls in `calls` (id to tool name). A success holds the result text; a failure holds
/// empty content and the error, its type taken from `error_kinds` (by call id, default `unknown`).
pub fn tool_messages(results: &Message, calls: &HashMap<String, String>, error_kinds: &HashMap<String, String>) -> Vec<ChatMessage> {
    let Some(blocks) = (match &results.content {
        mirage_model::types::Content::Blocks(blocks) => Some(blocks),
        mirage_model::types::Content::Text(_) => None,
    }) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some(r),
            _ => None,
        })
        .map(|r| {
            let text = match &r.content {
                Some(mirage_model::types::Content::Text(t)) => t.clone(),
                Some(mirage_model::types::Content::Blocks(bs)) => Message::user_blocks(bs.clone()).text(),
                None => String::new(),
            };
            let failed = r.is_error == Some(true);
            ChatMessage::Tool(ToolMessage {
                id: Some(short_uuid()),
                content: MessageContent::Text(if failed { String::new() } else { text.clone() }),
                tool_call_id: Some(r.tool_use_id.clone()),
                function: Some(calls.get(&r.tool_use_id).cloned().unwrap_or_default()),
                error: failed.then(|| ToolCallError { kind: error_kinds.get(&r.tool_use_id).cloned().unwrap_or_else(|| "unknown".into()), message: text, extra: Map::new() }),
                ..Default::default()
            })
        })
        .collect()
}

/// A finished tool loop as Inspect's messages and last output: each reply as an assistant message, each batch
/// of tool results as tool messages. `responses` are the loop's replies in order, `times` each call's seconds,
/// and `filtered` the API message when the last call was blocked by the output filter (recorded as
/// [`content_filtered_output`] for `model`). The last output is None when no call returned.
pub fn loop_transcript(
    messages: &[Message],
    responses: &[Response],
    times: &[f64],
    has_tools: bool,
    filtered: Option<(&str, &str)>,
    error_kinds: &HashMap<String, String>,
) -> (Vec<ChatMessage>, Option<ModelOutput>) {
    let mut out = Vec::new();
    let mut last = None;
    let mut calls = HashMap::new();
    let mut replies = responses.iter().zip(times.iter().map(|t| Some(*t)).chain(std::iter::repeat(None)));
    for message in messages {
        match message.role {
            Role::Assistant => match replies.next() {
                Some((response, time)) => {
                    let assistant = assistant_message(response, has_tools);
                    for call in assistant.tool_calls.iter().flatten() {
                        calls.insert(call.id.clone(), call.function.clone());
                    }
                    out.push(ChatMessage::Assistant(assistant.clone()));
                    last = Some(model_output(response, assistant, time));
                }
                None => {
                    if let Some((model, api_message)) = filtered {
                        let output = content_filtered_output(model, api_message);
                        out.push(ChatMessage::Assistant(output.message().cloned().expect("one choice")));
                        last = Some(output);
                    }
                }
            },
            Role::User => out.extend(tool_messages(message, &calls, error_kinds)),
        }
    }
    (out, last)
}

#[cfg(test)]
mod tests {
    use mirage_model::types::{RedactedThinkingBlock, ThinkingBlock, ToolUseBlock};
    use mirage_model::{StopReason as ApiStop, tool_result};
    use serde_json::json;

    use super::*;

    #[test]
    fn a_reply_converts_as_inspects_provider_does() {
        let mut reply = Response::new(
            vec![
                ContentBlock::Thinking(ThinkingBlock { thinking: String::new(), signature: "sig".into(), ..Default::default() }),
                ContentBlock::text("Looking <result>it</result> up."),
                ContentBlock::ToolUse(ToolUseBlock::new("toolu_1", "web_search", json!({"query": "q"}))),
            ],
            ApiStop::ToolUse,
        );
        reply.model = "claude-haiku-5-5".into();
        reply.id = "msg_1".into();
        reply.usage =
            serde_json::from_value(json!({"input_tokens": 2, "output_tokens": 10, "cache_creation_input_tokens": 30, "cache_read_input_tokens": 40, "output_tokens_details": {"thinking_tokens": 7}}))
                .unwrap();
        reply.extra.insert("context_management".into(), Value::Null);
        let message = assistant_message(&reply, true);
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["content"], json!([{"type": "reasoning", "reasoning": "sig", "summary": "", "redacted": true}, {"type": "text", "text": "Looking it up."}]));
        assert_eq!(value["tool_calls"], json!([{"id": "toolu_1", "function": "web_search", "arguments": {"query": "q"}, "type": "function"}]));
        assert_eq!((value["source"].as_str(), value["model"].as_str()), (Some("generate"), Some("claude-haiku-5-5")));
        let output = serde_json::to_value(model_output(&reply, message, Some(1.5))).unwrap();
        assert_eq!(output["choices"][0]["stop_reason"], "tool_calls");
        assert_eq!(output["usage"], json!({"input_tokens": 2, "output_tokens": 10, "total_tokens": 82, "input_tokens_cache_write": 30, "input_tokens_cache_read": 40, "reasoning_tokens": 7}));
        assert_eq!((output["input_context_tokens"].as_u64(), output["response_id"].as_str()), (Some(72), Some("msg_1")));
        assert_eq!(output["metadata"], json!({"extra_body": {"context_management": null}}));
        assert_eq!(output["completion"], "Looking it up.");
    }

    #[test]
    fn stop_details_are_normalised_as_inspect_does() {
        let cyber = json!({"type": "refusal", "category": "cyber", "explanation": null});
        assert_eq!(stop_details(Some(&cyber)), Some(json!({"type": "refusal", "category": "cyber", "explanation": "Content filtered: cyber", "categories": [{"category": "cyber"}]})));
        assert_eq!(stop_details(Some(&json!({"type": "refusal", "category": null, "explanation": null}))), None);
        assert_eq!(stop_details(Some(&Value::Null)), None);
        let said = json!({"type": "refusal", "category": null, "explanation": "Declined."});
        assert_eq!(stop_details(Some(&said)), Some(json!({"type": "refusal", "explanation": "Declined.", "categories": []})));
    }

    #[test]
    fn redacted_thinking_keeps_its_data_and_no_tool_calls_means_none() {
        let reply = Response::new(vec![ContentBlock::RedactedThinking(RedactedThinkingBlock { data: "enc".into(), ..Default::default() })], ApiStop::EndTurn);
        let value = serde_json::to_value(assistant_message(&reply, false)).unwrap();
        assert_eq!(value["content"], json!([{"type": "reasoning", "reasoning": "enc", "redacted": true}]));
        assert!(value.get("tool_calls").is_none());
    }

    #[test]
    fn a_filtered_reply_is_inspects_stock_refusal() {
        let output = serde_json::to_value(content_filtered_output("claude-haiku-5-5", "Output blocked by content filtering policy")).unwrap();
        assert_eq!(output["choices"][0]["message"]["content"], CONTENT_FILTER_REFUSAL);
        assert_eq!(output["choices"][0]["stop_reason"], "content_filter");
        assert_eq!(output["completion"], CONTENT_FILTER_REFUSAL);
        assert_eq!(output["error"], "output blocked by content filtering policy");
        assert_eq!(output["model"], "claude-haiku-5-5");
    }

    #[test]
    fn tool_results_become_tool_messages_with_their_function() {
        let results = Message::user_blocks(vec![tool_result("a", &Ok("found".into())), tool_result("b", &Err("Tool nope not found".into()))]);
        let calls = HashMap::from([("a".to_owned(), "web_search".to_owned()), ("b".to_owned(), "nope".to_owned())]);
        let kinds = HashMap::from([("b".to_owned(), "parsing".to_owned())]);
        let msgs: Vec<Value> = tool_messages(&results, &calls, &kinds).iter().map(|m| serde_json::to_value(m).unwrap()).collect();
        assert_eq!((msgs[0]["content"].as_str(), msgs[0]["function"].as_str(), msgs[0]["tool_call_id"].as_str()), (Some("found"), Some("web_search"), Some("a")));
        assert!(msgs[0].get("error").is_none());
        assert_eq!(msgs[1]["content"], "");
        assert_eq!(msgs[1]["error"], json!({"type": "parsing", "message": "Tool nope not found"}));
    }
}
