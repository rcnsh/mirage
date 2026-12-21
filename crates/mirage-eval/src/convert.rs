//! A model's messages to Inspect's and back, each provider's recorded as `inspect_ai` 0.3.297's own provider
//! records one: a Claude reply's here (`model_output_from_message`, `resolve_chat_input`), an OpenAI reply's in
//! [`openai`].

pub mod openai;

use std::collections::{HashMap, HashSet};

use mirage_inspect::{
    AssistantMessage, ChatCompletionChoice, ChatMessage, Content, ContentDocument, ContentReasoning, ContentText, MessageContent, ModelOutput, ModelUsage, StopReason, ToolCall, ToolCallError,
    ToolMessage, short_uuid,
};
use mirage_model::types::{Content as ApiContent, RedactedThinkingBlock, System, ThinkingBlock, ToolResultBlock};
use mirage_model::{CONTENT_FILTER_REFUSAL, ContentBlock, Message, Provider, Response, Role, ToolUseBlock, Usage};
use serde_json::{Map, Value};

/// Fields of a reply the Anthropic SDK models itself; every other top-level field lands in Inspect's
/// `metadata.extra_body`.
const SDK_FIELDS: [&str; 3] = ["container", "diagnostics", "stop_details"];
/// A gateway's account of a call holds its costs, ids and a fingerprint of the caller, so no log keeps it: a
/// sample records who answered in `served_by`.
const UNLOGGED: &str = mirage_model::types::PROVIDER_METADATA;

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

/// Inspect's `message_stop_reason`; `unknown` for a reply with none.
pub fn stop_reason(response: &Response) -> StopReason {
    response.stop_reason.as_ref().map_or(StopReason::Unknown, inspect_stop_reason)
}

/// As Inspect's Anthropic provider maps it: `refusal` is `content_filter`, a reason it doesn't map `unknown`.
pub fn inspect_stop_reason(reason: &mirage_model::StopReason) -> StopReason {
    StopReason::named(reason.inspect())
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

/// A Claude reply's content is always a list: thinking becomes a redacted reasoning part holding the signature
/// (its summary is the thinking text), redacted thinking a redacted part holding the data. With tools in the
/// request, `<result>` tags are stripped from text, as Inspect does. Server tool blocks are left out (mirage serves
/// its tools on the client).
pub fn assistant_message(response: &Response, provider: &Provider, has_tools: bool) -> AssistantMessage {
    if *provider == Provider::OpenAi {
        return openai::assistant_message(response);
    }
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

/// `time` is the call's seconds. The reply's undeclared fields go under `metadata.extra_body`.
pub fn model_output(response: &Response, message: AssistantMessage, time: Option<f64>) -> ModelOutput {
    let mut choice = ChatCompletionChoice { message, stop_reason: stop_reason(response), extra: Map::new() };
    if let Some(details) = stop_details(response.extra.get("stop_details")) {
        choice.extra.insert("stop_details".into(), details);
    }
    let extra_body: Map<String, Value> = response.extra.iter().filter(|(k, _)| !SDK_FIELDS.contains(&k.as_str()) && *k != UNLOGGED).map(|(k, v)| (k.clone(), v.clone())).collect();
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

/// The key a stock refusal's metadata keeps the reply the filter stopped under: `content`, the text and reasoning
/// parts that had arrived, as an assistant message's. The user got none of it.
pub const STOPPED_REPLY: &str = "stopped_reply";

/// What Inspect records when the provider's output filter blocks a reply (`handle_bad_request`): its stock
/// refusal as a plain-string assistant message from `model` (the API model id), stop reason `content_filter`,
/// and the API's message, lowercased, as the output's `error`. `stopped` is what had arrived of the reply, kept in
/// the message's metadata ([`STOPPED_REPLY`]), which Inspect leaves alone.
pub fn content_filtered_output(model: &str, api_message: &str, stopped: Vec<Content>) -> ModelOutput {
    let metadata = (!stopped.is_empty()).then(|| Map::from_iter([(STOPPED_REPLY.to_owned(), serde_json::json!({"content": stopped}))]));
    let message = AssistantMessage {
        id: Some(short_uuid()),
        content: MessageContent::Text(CONTENT_FILTER_REFUSAL.into()),
        source: Some("generate".into()),
        metadata,
        model: Some(model.to_owned()),
        ..Default::default()
    };
    let mut output = ModelOutput::from_message(message, StopReason::ContentFilter);
    output.error = Some(api_message.to_lowercase());
    output
}

/// A success holds the result text; a failure holds empty content and the error, its type from `error_kinds` (by
/// call id, default `unknown`). A result that handed over a file holds its text and the file, as Inspect records
/// a tool that returns both, and its metadata the result as text ([`RESULT_TEXT`], from `read_as_text` by call
/// id).
pub fn tool_messages(results: &Message, calls: &HashMap<String, String>, error_kinds: &HashMap<String, String>, read_as_text: &HashMap<String, String>) -> Vec<ChatMessage> {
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
            let (text, files) = match &r.content {
                Some(mirage_model::types::Content::Text(t)) => (t.clone(), Vec::new()),
                Some(mirage_model::types::Content::Blocks(bs)) => (Message::user_blocks(bs.clone()).text(), bs.iter().filter_map(file_part).collect()),
                None => (String::new(), Vec::new()),
            };
            let failed = r.is_error == Some(true);
            let content = match (failed, files.is_empty()) {
                (true, _) => MessageContent::Text(String::new()),
                (false, true) => MessageContent::Text(text.clone()),
                (false, false) => MessageContent::Parts(std::iter::once(Content::text(text.clone())).chain(files).collect()),
            };
            ChatMessage::Tool(ToolMessage {
                id: Some(short_uuid()),
                content,
                metadata: read_as_text.get(&r.tool_use_id).map(|read| Map::from_iter([(RESULT_TEXT.to_owned(), Value::from(read.as_str()))])),
                tool_call_id: Some(r.tool_use_id.clone()),
                function: Some(calls.get(&r.tool_use_id).cloned().unwrap_or_default()),
                error: failed.then(|| ToolCallError { kind: error_kinds.get(&r.tool_use_id).cloned().unwrap_or_else(|| "unknown".into()), message: text, extra: Map::new() }),
                ..Default::default()
            })
        })
        .collect()
}

/// A tool message's metadata key for its result as text, where the model was handed a file with it: what a
/// reader that takes no file reads ([`crate::logs::read_text`]).
pub const RESULT_TEXT: &str = "text";

/// A `document` block that holds its file in base64, as the part Inspect records it as.
fn file_part(block: &ContentBlock) -> Option<Content> {
    let ContentBlock::Other(block) = block else { return None };
    let source = block.get("source").filter(|source| block["type"] == "document" && source["type"] == "base64")?;
    Some(Content::Document(ContentDocument::inline(source["media_type"].as_str()?, source["data"].as_str()?)))
}

/// The block [`file_part`] reads. None for a file the part doesn't hold (a path, an attachment's name).
fn file_block(file: &ContentDocument) -> Option<ContentBlock> {
    let data = file.base64()?;
    Some(ContentBlock::Other(serde_json::json!({"type": "document", "source": {"type": "base64", "media_type": file.mime_type, "data": data}})))
}

/// What Inspect's Anthropic provider sends for an empty message or text.
const NO_CONTENT: &str = "(no content)";

/// As Inspect's Anthropic provider converts one (`resolve_chat_input`): tool results become user messages of
/// `tool_result` blocks, reasoning the thinking blocks it came from, and consecutive user messages are merged. An
/// assistant message is sent again as what the model sent (for an OpenAI model, the output items it was).
pub fn api_messages(history: &[ChatMessage], provider: &Provider) -> (Option<System>, Vec<Message>) {
    let calls: HashSet<&str> = history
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
            ChatMessage::Assistant(m) => Message::assistant(match provider {
                Provider::Anthropic | Provider::Endpoint(_) => assistant_blocks(&m.content, m.tool_calls.as_deref().unwrap_or_default()),
                Provider::OpenAi => openai::assistant_blocks(m),
            }),
            ChatMessage::Tool(m) if m.tool_call_id.as_deref().is_some_and(|id| calls.contains(id)) => Message::user_blocks(vec![tool_result_block(m)]),
            ChatMessage::Tool(m) => Message::user(orphan_text(m)),
        };
        match out.last_mut() {
            Some(last) if last.role == Role::User && param.role == Role::User => last.content = combine(std::mem::replace(&mut last.content, ApiContent::Text(String::new())), param.content),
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

fn user_content(content: &MessageContent) -> ApiContent {
    match content {
        MessageContent::Text(text) => ApiContent::Text(if text.is_empty() { NO_CONTENT.into() } else { text.clone() }),
        MessageContent::Parts(parts) if parts.is_empty() => ApiContent::Blocks(vec![ContentBlock::text(NO_CONTENT)]),
        MessageContent::Parts(parts) => ApiContent::Blocks(parts.iter().filter_map(part_block).collect()),
    }
}

/// One content part as a block (`message_block_params`).
fn part_block(part: &Content) -> Option<ContentBlock> {
    match part {
        Content::Text(t) => Some(ContentBlock::text(if t.text.is_empty() { NO_CONTENT } else { &t.text })),
        Content::Reasoning(r) => Some(match (&r.summary, &r.signature) {
            // What the provider records a thinking block as: the signature, with the thinking as its summary.
            (Some(summary), _) => ContentBlock::Thinking(ThinkingBlock { thinking: summary.clone(), signature: r.reasoning.clone(), ..Default::default() }),
            (None, Some(signature)) if r.redacted => ContentBlock::RedactedThinking(RedactedThinkingBlock { data: signature.clone(), ..Default::default() }),
            // A redacted block keeps its data as the reasoning.
            (None, None) if r.redacted => ContentBlock::RedactedThinking(RedactedThinkingBlock { data: r.reasoning.clone(), ..Default::default() }),
            // Inspect's older form of Claude's thinking: the text with its signature.
            (None, Some(signature)) => ContentBlock::Thinking(ThinkingBlock { thinking: r.reasoning.clone(), signature: signature.clone(), ..Default::default() }),
            (None, None) => ContentBlock::text(r.reasoning.clone()),
        }),
        Content::Document(file) => file_block(file),
        Content::Image(_) | Content::Other(_) => None,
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
            (ApiContent::Text(text), true)
        }
        None => match &m.content {
            MessageContent::Text(text) => (ApiContent::Blocks(vec![ContentBlock::text(if text.is_empty() { NO_CONTENT } else { text })]), false),
            MessageContent::Parts(parts) => (ApiContent::Blocks(parts.iter().filter_map(part_block).collect()), false),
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
fn combine(a: ApiContent, b: ApiContent) -> ApiContent {
    match (a, b) {
        (ApiContent::Text(a), ApiContent::Text(b)) => ApiContent::Text(format!("{a}\n{b}")),
        (a, b) => {
            let blocks = |c: ApiContent| match c {
                ApiContent::Text(t) => vec![ContentBlock::text(t)],
                ApiContent::Blocks(bs) => bs,
            };
            let mut out = blocks(a);
            out.extend(blocks(b));
            ApiContent::Blocks(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use mirage_model::{StopReason as ApiStop, tool_result};
    use serde_json::json;

    use super::*;

    #[test]
    fn each_api_stop_reason_maps_to_inspects() {
        let table = [
            (ApiStop::EndTurn, StopReason::Stop),
            (ApiStop::StopSequence, StopReason::Stop),
            (ApiStop::ToolUse, StopReason::ToolCalls),
            (ApiStop::MaxTokens, StopReason::MaxTokens),
            (ApiStop::Refusal, StopReason::ContentFilter),
            (ApiStop::PauseTurn, StopReason::Unknown),
            (ApiStop::ModelContextWindowExceeded, StopReason::Unknown),
            (ApiStop::Other("compaction".into()), StopReason::Unknown),
        ];
        for (api, inspect) in table {
            assert_eq!(inspect_stop_reason(&api), inspect, "{api:?}");
            assert_eq!(inspect_stop_reason(&api).as_str(), api.inspect(), "{api:?}");
        }
    }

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
        let message = assistant_message(&reply, &Provider::Anthropic, true);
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
        let value = serde_json::to_value(assistant_message(&reply, &Provider::Anthropic, false)).unwrap();
        assert_eq!(value["content"], json!([{"type": "reasoning", "reasoning": "enc", "redacted": true}]));
        assert!(value.get("tool_calls").is_none());
    }

    #[test]
    fn a_filtered_reply_is_inspects_stock_refusal() {
        let output = serde_json::to_value(content_filtered_output("claude-haiku-5-5", "Output blocked by content filtering policy", Vec::new())).unwrap();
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
        let msgs: Vec<Value> = tool_messages(&results, &calls, &kinds, &HashMap::new()).iter().map(|m| serde_json::to_value(m).unwrap()).collect();
        assert_eq!((msgs[0]["content"].as_str(), msgs[0]["function"].as_str(), msgs[0]["tool_call_id"].as_str()), (Some("found"), Some("web_search"), Some("a")));
        assert!(msgs[0].get("error").is_none());
        assert_eq!(msgs[1]["content"], "");
        assert_eq!(msgs[1]["error"], json!({"type": "parsing", "message": "Tool nope not found"}));
    }

    #[test]
    fn a_history_converts_as_inspects_provider_does() {
        let call = ToolCall::new("c1", "web_fetch", serde_json::from_value(json!({"url": "u"})).unwrap());
        let assistant = AssistantMessage {
            content: MessageContent::Parts(vec![
                Content::Reasoning(ContentReasoning { reasoning: "sig".into(), summary: Some("think".into()), redacted: true, ..Default::default() }),
                Content::text(""),
            ]),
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
        let (system, messages) = api_messages(&history, &Provider::Anthropic);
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
        let (_, messages) = api_messages(&[ChatMessage::user("hi"), orphan], &Provider::Anthropic);
        assert_eq!(serde_json::to_value(&messages).unwrap(), json!([{"role": "user", "content": "hi\n[Tool result for web_search]\nfound"}]));
    }

    #[test]
    fn a_reply_recorded_and_sent_again_is_the_reply() {
        let reply = Response::new(
            vec![
                ContentBlock::Thinking(ThinkingBlock { thinking: "Let me look.".into(), signature: "sig".into(), ..Default::default() }),
                ContentBlock::RedactedThinking(RedactedThinkingBlock { data: "enc".into(), ..Default::default() }),
                ContentBlock::text("Searching."),
                ContentBlock::ToolUse(ToolUseBlock::new("toolu_1", "web_search", json!({"query": "q"}))),
                ContentBlock::ToolUse(ToolUseBlock::new("toolu_2", "web_fetch", json!({"url": "https://example.com/"}))),
            ],
            ApiStop::ToolUse,
        );
        let results = Message::user_blocks(vec![tool_result("toolu_1", &Ok("found".into())), tool_result("toolu_2", &Err("Found 1 validation errors".into()))]);
        let assistant = assistant_message(&reply, &Provider::Anthropic, true);
        let calls = HashMap::from([("toolu_1".to_owned(), "web_search".to_owned()), ("toolu_2".to_owned(), "web_fetch".to_owned())]);
        let mut history = vec![ChatMessage::user("hi"), ChatMessage::Assistant(assistant)];
        history.extend(tool_messages(&results, &calls, &HashMap::new(), &HashMap::new()));
        let (_, sent) = api_messages(&history, &Provider::Anthropic);
        assert_eq!(serde_json::to_value(&sent[1].content).unwrap(), serde_json::to_value(&reply.content).unwrap());
        // A result's text survives; an error's message is sent as a bare string, as Inspect sends it.
        assert_eq!(
            serde_json::to_value(&sent[2]).unwrap(),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "found"}], "is_error": false},
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "Found 1 validation errors", "is_error": true},
            ]})
        );
    }
}
