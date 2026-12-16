//! The gateway's own Messages API streaming code (`messages.rs`, `clientfetch::Tap`) against
//! mirage-model's (`SseDecoder`, `Accumulator`, `events_for`, the error status table), over the same
//! inputs: streams built from the recorded API traffic in `tests/fixtures/`, and crafted streams for
//! each way the two could differ, split at every byte and sent with CRLF line ends.
//!
//! Each (case, stage) gets a verdict, and the test fails when any verdict differs from the table
//! in [`EXPECTED`], so every difference between the two is written down here and none appears
//! unnoticed. Run with `--nocapture` to see the report.

use std::collections::{BTreeMap, HashMap};

use futures::future::BoxFuture;
use mirage_core::world::Allow;
use mirage_gateway::clientfetch::Tap;
use mirage_gateway::messages::{UpstreamError, accumulate, error_status, render_sse, sse_events};
use mirage_gateway::webtools::{self, WebBackend};
use mirage_model::stream::{Accumulator, SseDecoder, StreamEvent, events_for};
use mirage_model::types::ApiErrorBody;
use mirage_model::{Error, Response};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// SSE framing: the `data:` payloads each side reads, as JSON.
    Decode,
    /// The message rebuilt from the events (what is logged, sent upstream next round, and the
    /// non-streaming client's body), or the error status the client gets.
    Accumulate,
    /// The SSE a streaming client receives for the same message.
    Render,
    /// The WebFetch calls the passthrough tap records.
    Tap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Byte for byte the same.
    Same,
    /// The same JSON, with keys in another order.
    KeyOrder,
    /// Both fail with the same status, with different error text.
    ErrorText,
    /// Different results.
    Differs,
}

use Stage::*;
use Verdict::*;

/// Every (case, stage) whose verdict is more than key order. Variants of a case (CRLF, each
/// split) share its row, which holds the worst verdict among them.
const EXPECTED: &[(&str, Stage, Verdict)] = &[
    // mirage-model refuses a block that starts at the wrong index; the gateway appends it anyway.
    ("block-start-out-of-order", Accumulate, Differs),
    // A bare `data` line: an empty data field to mirage-model (as the SSE spec and the SDKs read
    // it, so the event's JSON fails to parse); the gateway ignores the line.
    ("data-without-colon", Decode, Differs),
    ("data-without-colon", Accumulate, Differs),
    // Broken streams: both a 502, each with its own reason.
    ("delta-for-missing-block", Accumulate, ErrorText),
    // An `error` event: same status, but mirage-model rebuilds the body from the error alone
    // (dropping `request_id` and anything else beside it), turns a content-filter error into
    // ContentFiltered with no body, and can't read an error event without an `error` object (502
    // where the gateway gives 500 and passes the event on).
    ("error-before-start", Accumulate, Differs),
    ("error-content-filter", Accumulate, Differs),
    ("error-mid-stream", Accumulate, Differs),
    ("error-without-error-object", Accumulate, Differs),
    // input_json_delta on a text block: the gateway fails the stream (502), mirage-model ignores it.
    ("json-delta-on-text-block", Accumulate, Differs),
    // Lines ended by a lone CR: the gateway splits them (as Python's universal newlines and the
    // SSE spec do); mirage-model reads the whole body as one line.
    ("lone-cr-line-ends", Decode, Differs),
    ("lone-cr-line-ends", Accumulate, Differs),
    ("malformed-json", Accumulate, ErrorText),
    // An mcp_tool_use block's streamed input: the gateway fails the stream (only tool_use and
    // server_tool_use may take input_json_delta), mirage-model rebuilds it.
    ("mcp-tool-use-input-streamed", Accumulate, Differs),
    // A message_start missing id/type/role/model/usage: mirage-model fills in its defaults.
    ("minimal-message-start", Accumulate, Differs),
    ("minimal-message-start", Render, Differs),
    // A null count in message_delta's usage: the gateway writes the null over the earlier count,
    // mirage-model keeps the earlier count (as the SDKs do).
    ("null-usage-in-message-delta", Accumulate, Differs),
    // message_delta with a stop reason and then no message_stop: complete to the gateway, cut
    // short (502) to mirage-model.
    ("stop-reason-without-message-stop", Accumulate, Differs),
    // text_delta on a thinking block: the gateway adds a `text` field to the thinking block,
    // mirage-model ignores it.
    ("text-delta-on-thinking-block", Accumulate, Differs),
    ("text-delta-without-text", Accumulate, ErrorText),
    // A tool call whose whole input in content_block_start is falsy but not null (`[]`): the
    // gateway makes it `{}`, mirage-model keeps it.
    ("tool-input-list-in-start", Accumulate, Differs),
    // A known block missing a required field (tool_use without `id`): the gateway passes it on,
    // mirage-model's types refuse it (502), and can't write it.
    ("tool-use-missing-id", Accumulate, Differs),
    ("tool-use-missing-id", Render, Differs),
    // An unknown event before message_start: the gateway fails the stream, mirage-model ignores it.
    ("unknown-event-before-start", Accumulate, Differs),
    ("webfetch-lone-cr-line-ends", Decode, Differs),
    ("webfetch-lone-cr-line-ends", Accumulate, ErrorText),
    // The tap: mirage-model's decoder joins an event's `data:` lines and reads a last event
    // without its blank line; the tap parses each line alone and drops an unfinished event.
    ("webfetch-multi-line-data", Tap, Differs),
    ("webfetch-without-final-blank-line", Tap, Differs),
];

/// Key order: in the Accumulate and Render stages every message the two write differs in it.
/// mirage-model writes a message's and its usage's known fields in its structs' order
/// (`id, type, role, model, content, stop_reason, stop_sequence, usage`, then the rest as they
/// came; usage `input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens`,
/// then the rest), and a block's known fields first (a text block's `citations` after `text`).
/// The gateway keeps the order the upstream sent, and writes `message_start`'s `content`,
/// `stop_reason` and `stop_sequence` last. Only these, which end in the same error on both
/// sides, come out the same.
const KEY_ORDER_SAME: &[&str] = &["empty-body", "no-message-start", "stops-early", "webfetch-multi-line-data", "webfetch-without-final-blank-line"];

// --- building streams ---

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn sse(events: &[Value]) -> Vec<u8> {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or_default())).collect::<String>().into_bytes()
}

/// A `message` as the API sends it in `message_start`, keys in the API's order (as recorded).
fn start_message() -> Value {
    json!({
        "model": "claude-opus-5-5", "id": "msg_1", "type": "message", "role": "assistant", "content": [],
        "container": null, "stop_reason": null, "stop_sequence": null, "stop_details": null,
        "usage": {"input_tokens": 12, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 3, "output_tokens": 1, "service_tier": "standard"},
    })
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": start_message()})
}

fn ping() -> Value {
    json!({"type": "ping"})
}

fn block_start(index: usize, block: Value) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn delta(index: usize, delta: Value) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": delta})
}

fn text_delta(index: usize, text: &str) -> Value {
    delta(index, json!({"type": "text_delta", "text": text}))
}

fn json_delta(index: usize, partial: &str) -> Value {
    delta(index, json!({"type": "input_json_delta", "partial_json": partial}))
}

fn block_stop(index: usize) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn message_delta(stop: &str) -> Value {
    json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 7}})
}

fn message_stop() -> Value {
    json!({"type": "message_stop"})
}

fn text_block(index: usize, text: &str) -> Vec<Value> {
    vec![block_start(index, json!({"type": "text", "text": ""})), text_delta(index, text), block_stop(index)]
}

/// A whole stream: message_start, a ping, these events, message_delta and message_stop.
fn whole(events: Vec<Value>, stop: &str) -> Vec<u8> {
    let mut all = vec![message_start(), ping()];
    all.extend(events);
    all.push(message_delta(stop));
    all.push(message_stop());
    sse(&all)
}

/// Splits a string into pieces of `n` characters.
fn pieces(s: &str, n: usize) -> Vec<String> {
    s.chars().collect::<Vec<_>>().chunks(n).map(|c| c.iter().collect()).collect()
}

/// The events the API streams for a block: its start (empty text, `{}` input), its content in
/// several deltas, and its stop. Result blocks and unknown blocks start whole.
fn streamed_block(index: usize, block: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    match block["type"].as_str().unwrap() {
        "text" => {
            let mut start = block.clone();
            start["text"] = json!("");
            if start.get("citations").is_some() {
                start["citations"] = json!([]);
            }
            out.push(block_start(index, start));
            for c in block.get("citations").and_then(Value::as_array).into_iter().flatten() {
                out.push(delta(index, json!({"type": "citations_delta", "citation": c})));
            }
            for p in pieces(block["text"].as_str().unwrap(), 23) {
                out.push(text_delta(index, &p));
            }
        }
        "thinking" => {
            out.push(block_start(index, json!({"type": "thinking", "thinking": "", "signature": ""})));
            for p in pieces(block["thinking"].as_str().unwrap(), 31) {
                out.push(delta(index, json!({"type": "thinking_delta", "thinking": p})));
            }
            out.push(delta(index, json!({"type": "signature_delta", "signature": block["signature"]})));
        }
        "tool_use" | "server_tool_use" => {
            let mut start = block.clone();
            start["input"] = json!({});
            out.push(block_start(index, start));
            for p in pieces(&block["input"].to_string(), 8) {
                out.push(json_delta(index, &p));
            }
        }
        _ => out.push(block_start(index, block.clone())),
    }
    out.push(block_stop(index));
    out
}

/// A stream of a recorded reply: the recorded `message_start` and `message_delta`, and each block
/// streamed as the API streams it.
fn recorded_stream(message_start: &Value, content: &[Value], message_delta: &Value) -> Vec<u8> {
    let mut events = vec![json!({"type": "message_start", "message": message_start}), ping()];
    for (i, b) in content.iter().enumerate() {
        events.extend(streamed_block(i, b));
    }
    events.push(message_delta.clone());
    events.push(message_stop());
    sse(&events)
}

fn recorded_cases() -> Vec<(String, Vec<u8>)> {
    let search = fixture("claude_code_search_call.json");
    let r = &search["response"];
    let native = fixture("anthropic_native_web_tools.json");
    let fetch = fixture("claude_code_fetch_call.json");
    let mut tool_delta = r["message_delta"].clone();
    tool_delta["delta"]["stop_reason"] = json!("tool_use");
    vec![
        ("recorded/search-call".into(), recorded_stream(&r["message_start"], r["content"].as_array().unwrap(), &r["message_delta"])),
        ("recorded/native-web-tools".into(), recorded_stream(&r["message_start"], native["content"].as_array().unwrap(), &r["message_delta"])),
        ("recorded/webfetch-call".into(), recorded_stream(&r["message_start"], &[json!({"type": "text", "text": "I'll read the downloads page."}), fetch["tool_use"].clone()], &tool_delta)),
    ]
}

fn crafted_cases() -> Vec<(String, Vec<u8>)> {
    let tool = |index: usize, kind: &str, input: Value| block_start(index, json!({"type": kind, "id": "toolu_1", "name": "web_search", "input": input}));
    let error = |kind: &str, message: &str| json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_1"});
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("text", whole(vec![block_start(0, json!({"type": "text", "text": ""})), text_delta(0, "Hel"), text_delta(0, "lo é😀"), block_stop(0)], "end_turn")),
        (
            "thinking-and-signature",
            whole(
                [
                    vec![
                        block_start(0, json!({"type": "thinking", "thinking": "", "signature": ""})),
                        delta(0, json!({"type": "thinking_delta", "thinking": "let me "})),
                        delta(0, json!({"type": "thinking_delta", "thinking": "think"})),
                        delta(0, json!({"type": "signature_delta", "signature": "EqQBCkYIBxgC"})),
                        block_stop(0),
                    ],
                    text_block(1, "done"),
                ]
                .concat(),
                "end_turn",
            ),
        ),
        ("redacted-thinking", whole([vec![block_start(0, json!({"type": "redacted_thinking", "data": "EmwKAhgB"})), block_stop(0)], text_block(1, "ok")].concat(), "end_turn")),
        (
            "tool-use-partial-json",
            whole(
                vec![tool(0, "tool_use", json!({})), json_delta(0, "{\"query\": \"caf"), json_delta(0, "é\", \"n\": 1.50, \"big\": 1234567890123"), json_delta(0, "45678901, \"e\": 1e3}"), block_stop(0)],
                "tool_use",
            ),
        ),
        (
            "server-tool-use-and-result",
            whole(
                [
                    vec![
                        block_start(0, json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {}, "caller": {"type": "direct"}})),
                        json_delta(0, "{\"query\": \"x\"}"),
                        block_stop(0),
                        block_start(1, json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [{"type": "web_search_result", "title": "T", "url": "https://e.com/", "encrypted_content": "abc", "page_age": null}], "caller": {"type": "direct"}})),
                        block_stop(1),
                    ],
                    text_block(2, "found"),
                ]
                .concat(),
                "end_turn",
            ),
        ),
        (
            "citations",
            whole(
                vec![
                    block_start(0, json!({"type": "text", "text": "", "citations": []})),
                    delta(0, json!({"type": "citations_delta", "citation": {"type": "web_search_result_location", "url": "https://e.com/", "title": "T", "encrypted_index": "x", "cited_text": "c"}})),
                    text_delta(0, "cited"),
                    block_stop(0),
                ],
                "end_turn",
            ),
        ),
        ("unknown-block", whole(vec![block_start(0, json!({"type": "container_upload", "file_id": "f_1"})), block_stop(0)], "end_turn")),
        (
            "mcp-tool-use-input-streamed",
            whole(vec![block_start(0, json!({"type": "mcp_tool_use", "id": "mcptoolu_1", "name": "lookup", "server_name": "s", "input": {}})), json_delta(0, "{\"q\":"), json_delta(0, "\"x\"}"), block_stop(0)], "end_turn"),
        ),
        ("tool-input-whole-in-start", whole(vec![tool(0, "tool_use", json!({"query": "q"})), block_stop(0)], "tool_use")),
        ("tool-input-cut-off", whole(vec![tool(0, "tool_use", json!({})), json_delta(0, "{\"query\": \"unfin"), block_stop(0)], "max_tokens")),
        ("tool-input-null-in-start", whole(vec![tool(0, "tool_use", Value::Null), block_stop(0)], "tool_use")),
        ("tool-input-list-in-start", whole(vec![tool(0, "tool_use", json!([])), block_stop(0)], "tool_use")),
        ("tool-input-empty-no-deltas", whole(vec![tool(0, "tool_use", json!({})), block_stop(0)], "tool_use")),
        ("unknown-delta-type", whole(vec![block_start(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "compaction_delta", "content": "x"})), text_delta(0, "t"), block_stop(0)], "end_turn")),
        ("text-delta-on-thinking-block", whole(vec![block_start(0, json!({"type": "thinking", "thinking": "", "signature": ""})), text_delta(0, "stray"), block_stop(0)], "end_turn")),
        ("json-delta-on-text-block", whole(vec![block_start(0, json!({"type": "text", "text": ""})), json_delta(0, "{}"), block_stop(0)], "end_turn")),
        ("unknown-event-after-start", whole([vec![json!({"type": "future_event", "x": 1})], text_block(0, "t")].concat(), "end_turn")),
        ("unknown-event-before-start", [sse(&[json!({"type": "future_event"})]), whole(text_block(0, "t"), "end_turn")].concat()),
        ("ping-before-start", [sse(&[ping()]), whole(text_block(0, "t"), "end_turn")].concat()),
        ("error-mid-stream", sse(&[message_start(), error("overloaded_error", "Overloaded")])),
        ("error-content-filter", sse(&[message_start(), error("invalid_request_error", "Output blocked by content filtering policy")])),
        ("error-without-error-object", sse(&[message_start(), json!({"type": "error"})])),
        ("error-before-start", sse(&[error("rate_limit_error", "slow down")])),
        (
            "null-usage-in-message-delta",
            sse(&[
                message_start(),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"input_tokens": null, "cache_read_input_tokens": null, "output_tokens": 9}}),
                message_stop(),
            ]),
        ),
        (
            "message-delta-extra-fields",
            sse(&[
                message_start(),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null, "stop_details": {"type": "x"}, "container": {"id": "c"}}, "usage": {"output_tokens": 9, "server_tool_use": {"web_search_requests": 1}}, "context_management": {"applied_edits": []}}),
                message_stop(),
            ]),
        ),
        ("message-delta-without-usage", sse(&[message_start(), json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}}), message_stop()])),
        ("stop-reason-without-message-stop", sse(&[message_start(), text_block(0, "done")[0].clone(), text_delta(0, "done"), block_stop(0), message_delta("end_turn")])),
        ("no-message-start", sse(&text_block(0, "t"))),
        ("stops-early", sse(&[message_start(), block_start(0, json!({"type": "text", "text": "partial"}))])),
        ("delta-for-missing-block", sse(&[message_start(), text_delta(3, "x")])),
        ("block-start-out-of-order", whole(vec![block_start(1, json!({"type": "text", "text": "x"})), block_stop(1)], "end_turn")),
        ("malformed-json", b"event: message_start\ndata: {\"type\":\"message_st\n\n".to_vec()),
        ("tool-use-missing-id", whole(vec![block_start(0, json!({"type": "tool_use", "name": "web_search", "input": {"query": "q"}})), block_stop(0)], "tool_use")),
        (
            "minimal-message-start",
            sse(&[json!({"type": "message_start", "message": {"content": []}}), text_block(0, "t")[0].clone(), text_delta(0, "t"), block_stop(0), message_delta("end_turn"), message_stop()]),
        ),
        ("text-delta-without-text", sse(&[message_start(), block_start(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "text_delta"}))])),
        ("message-start-twice", [sse(&[message_start()]), whole(text_block(0, "t"), "end_turn")].concat()),
        ("stop-sequence", sse(&[message_start(), json!({"type": "message_delta", "delta": {"stop_reason": "stop_sequence", "stop_sequence": "END"}, "usage": {"output_tokens": 2}}), message_stop()])),
        (
            "null-usage-in-message-start",
            sse(&[
                json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "usage": {"input_tokens": null, "output_tokens": 1, "cache_creation_input_tokens": null}}}),
                message_delta("end_turn"),
                message_stop(),
            ]),
        ),
        ("empty-content", whole(vec![], "end_turn")),
        (
            "content-in-message-start",
            sse(&[json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [{"type": "text", "text": "ignored"}], "usage": {"input_tokens": 1}}}), message_delta("end_turn"), message_stop()]),
        ),
        ("data-with-extra-whitespace", whole(text_block(0, "t"), "end_turn").replace_data_prefix("data:  \t")),
        ("multi-line-data", multi_line_data()),
        ("comments-and-other-fields", [b": keepalive\nid: 1\nretry: 100\n\n".to_vec(), whole(text_block(0, "t"), "end_turn")].concat()),
        ("last-event-without-blank-line", whole(text_block(0, "t"), "end_turn").strip_suffix(b"\n\n").unwrap().to_vec()),
        ("event-without-data", [b"event: ping\n\n".to_vec(), whole(text_block(0, "t"), "end_turn")].concat()),
        ("empty-data-line", [b"data:\n".to_vec(), whole(text_block(0, "t"), "end_turn")].concat()),
        ("data-without-colon", [b"data\n\n".to_vec(), whole(text_block(0, "t"), "end_turn")].concat()),
        ("lone-cr-line-ends", whole(text_block(0, "t"), "end_turn").iter().map(|&b| if b == b'\n' { b'\r' } else { b }).collect()),
        ("invalid-utf8", whole(text_block(0, "a\u{fffd}b"), "end_turn").replace_str("a\u{fffd}b", b"a\xffb")),
        ("empty-body", Vec::new()),
    ];
    cases.extend(webfetch_cases());
    cases.into_iter().map(|(n, b)| (n.to_string(), b)).collect()
}

fn webfetch_cases() -> Vec<(&'static str, Vec<u8>)> {
    let fetch = |index: usize, input: Value| block_start(index, json!({"type": "tool_use", "id": "toolu_2", "name": "WebFetch", "input": input}));
    vec![
        (
            "webfetch-two-calls",
            whole(
                vec![
                    fetch(0, json!({})),
                    json_delta(0, "{\"url\": \"https://a.example/\", "),
                    json_delta(0, "\"prompt\": \"q\"}"),
                    block_stop(0),
                    fetch(1, json!({"url": "https://b.example/", "prompt": "r"})),
                    block_stop(1),
                    block_start(2, json!({"type": "tool_use", "id": "toolu_3", "name": "Other", "input": {}})),
                    json_delta(2, "{\"url\": \"https://c.example/\"}"),
                    block_stop(2),
                ],
                "tool_use",
            ),
        ),
        ("webfetch-without-final-blank-line", sse(&[message_start(), fetch(0, json!({"url": "https://a.example/", "prompt": "q"})), block_stop(0)]).strip_suffix(b"\n\n").unwrap().to_vec()),
        (
            "webfetch-lone-cr-line-ends",
            sse(&[message_start(), fetch(0, json!({"url": "https://a.example/", "prompt": "q"})), block_stop(0)]).iter().map(|&b| if b == b'\n' { b'\r' } else { b }).collect(),
        ),
        ("webfetch-multi-line-data", {
            let one = String::from_utf8(sse(&[fetch(0, json!({"url": "https://a.example/", "prompt": "q"}))])).unwrap().replace(",\"content_block\"", "\ndata: ,\"content_block\"");
            [sse(&[message_start()]), one.into_bytes(), sse(&[block_stop(0)])].concat()
        }),
    ]
}

/// The same stream with every JSON payload split over two `data:` lines.
fn multi_line_data() -> Vec<u8> {
    let text = String::from_utf8(whole(text_block(0, "t"), "end_turn")).unwrap();
    text.split("\n\n")
        .filter(|f| !f.is_empty())
        .map(|f| {
            let (head, data) = f.split_once("\ndata: ").unwrap();
            let at = data.find(',').unwrap_or(data.len());
            format!("{head}\ndata: {}\ndata: {}\n\n", &data[..at], &data[at..])
        })
        .collect::<String>()
        .into_bytes()
}

trait Bytes {
    fn replace_data_prefix(&self, with: &str) -> Vec<u8>;
    fn replace_str(&self, from: &str, to: &[u8]) -> Vec<u8>;
}

impl Bytes for Vec<u8> {
    fn replace_data_prefix(&self, with: &str) -> Vec<u8> {
        String::from_utf8(self.clone()).unwrap().replace("data: ", with).into_bytes()
    }

    fn replace_str(&self, from: &str, to: &[u8]) -> Vec<u8> {
        let text = String::from_utf8(self.clone()).unwrap();
        let mut out = Vec::new();
        let mut rest = text.as_str();
        while let Some(i) = rest.find(from) {
            out.extend_from_slice(&rest.as_bytes()[..i]);
            out.extend_from_slice(to);
            rest = &rest[i + from.len()..];
        }
        out.extend_from_slice(rest.as_bytes());
        out
    }
}

// --- the two sides ---

/// What a client gets for a stream: the whole message, or an error status and body.
#[derive(Debug, Clone)]
enum Outcome {
    Message(Value),
    Failed { status: u16, body: Option<Value>, text: String },
}

fn from_gateway(e: UpstreamError) -> Outcome {
    let body: Option<Value> = serde_json::from_slice(&e.body).ok();
    let text = body.as_ref().and_then(|b| b["error"]["message"].as_str()).unwrap_or_default().to_string();
    Outcome::Failed { status: e.status, body, text }
}

/// As the gateway's upstream call reads a stream today: the whole body, decoded, then accumulated.
fn gateway_side(body: &[u8]) -> (Result<Vec<Value>, String>, Outcome) {
    let decoded = sse_events(&String::from_utf8_lossy(body)).map_err(|e| e.to_string());
    let outcome = match &decoded {
        Err(e) => from_gateway(UpstreamError::broken(e)),
        Ok(events) => match accumulate(events.clone()) {
            Ok(m) => Outcome::Message(m),
            Err(e) => from_gateway(e),
        },
    };
    (decoded, outcome)
}

/// mirage-model's decoder over `chunks`, each frame's data as JSON.
fn model_frames(chunks: &[&[u8]]) -> Vec<String> {
    let mut decoder = SseDecoder::new();
    let mut frames = Vec::new();
    for c in chunks {
        frames.extend(decoder.push(c));
    }
    frames.extend(decoder.finish());
    frames.into_iter().map(|f| f.data).collect()
}

fn model_side(chunks: &[&[u8]]) -> (Result<Vec<Value>, String>, Outcome) {
    let frames = model_frames(chunks);
    let decoded: Result<Vec<Value>, String> = frames.iter().map(|d| serde_json::from_str(d).map_err(|e| e.to_string())).collect();
    let mut acc = Accumulator::new();
    let result = (|| {
        for data in &frames {
            let frame = mirage_model::stream::SseFrame { event: None, data: data.clone() };
            acc.push(&frame.parse()?)?;
        }
        acc.finish()
    })();
    let outcome = match result {
        Ok(r) => Outcome::Message(serde_json::to_value(&r).unwrap()),
        Err(Error::Api { status, body, message, .. }) => Outcome::Failed { status, body: serde_json::from_str(&body).ok(), text: message },
        Err(Error::ContentFiltered { message, .. }) => Outcome::Failed { status: 400, body: None, text: message },
        // What the gateway would hand the client for a broken stream: its own 502 with the model's reason.
        Err(e) => from_gateway(UpstreamError::broken(match e {
            Error::Stream(m) => m,
            other => other.to_string(),
        })),
    };
    (decoded, outcome)
}

fn model_render(message: &Value) -> Result<String, String> {
    let response: Response = serde_json::from_value(message.clone()).map_err(|e| format!("not a Response: {e}"))?;
    Ok(events_for(&response).iter().map(StreamEvent::to_sse).collect())
}

/// What the tap would find with mirage-model's framing: `Tap`'s own event handling over
/// [`SseDecoder`] frames.
fn model_tap(chunks: &[&[u8]]) -> Vec<Value> {
    let mut partial: HashMap<u64, String> = HashMap::new();
    let mut start: HashMap<u64, Value> = HashMap::new();
    let mut found = Vec::new();
    let is_fetch = |b: &Value| b.get("type").and_then(Value::as_str) == Some("tool_use") && b.get("name").and_then(Value::as_str) == Some("WebFetch");
    for data in model_frames(chunks) {
        let Ok(ev) = serde_json::from_str::<Value>(&data) else { continue };
        let Some(index) = ev.get("index").and_then(Value::as_u64) else { continue };
        match ev.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                if let Some(block) = ev.get("content_block").filter(|b| is_fetch(b)) {
                    partial.insert(index, String::new());
                    start.insert(index, block.get("input").cloned().unwrap_or(Value::Null));
                }
            }
            Some("content_block_delta") => {
                let d = ev.get("delta");
                if d.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("input_json_delta")
                    && let Some(more) = d.and_then(|d| d.get("partial_json")).and_then(Value::as_str)
                    && let Some(p) = partial.get_mut(&index)
                {
                    p.push_str(more);
                }
            }
            Some("content_block_stop") => {
                let Some(p) = partial.remove(&index) else { continue };
                let s = start.remove(&index);
                let args = if p.is_empty() { s } else { serde_json::from_str(&p).ok() };
                if let Some(Value::Object(args)) = args {
                    found.push(Value::Object(args));
                }
            }
            _ => {}
        }
    }
    found
}

fn gateway_tap(chunks: &[&[u8]]) -> Vec<Value> {
    let mut tap = Tap::default();
    for c in chunks {
        tap.feed(c);
    }
    tap.close().into_iter().map(Value::Object).collect()
}

// --- comparing ---

fn json_verdict(a: &Value, b: &Value) -> Verdict {
    // As written, so key order counts.
    if serde_json::to_string(a).unwrap() == serde_json::to_string(b).unwrap() {
        Same
    } else if a == b {
        KeyOrder // serde_json's map equality ignores order
    } else {
        Differs
    }
}

fn list_verdict(a: &[Value], b: &[Value]) -> Verdict {
    if a.len() != b.len() {
        return Differs;
    }
    a.iter().zip(b).map(|(a, b)| json_verdict(a, b)).max_by_key(|v| *v as u8).unwrap_or(Same)
}

fn outcome_verdict(a: &Outcome, b: &Outcome) -> Verdict {
    match (a, b) {
        (Outcome::Message(a), Outcome::Message(b)) => json_verdict(a, b),
        (Outcome::Failed { status: s1, body: b1, text: t1 }, Outcome::Failed { status: s2, body: b2, text: t2 }) => {
            if s1 != s2 {
                return Differs;
            }
            match (b1, b2) {
                (Some(b1), Some(b2)) if b1 != b2 && t1 == t2 => Differs,
                _ if t1 != t2 => ErrorText,
                (None, Some(_)) | (Some(_), None) => Differs,
                _ => Same,
            }
        }
        _ => Differs,
    }
}

fn sse_verdict(a: &str, b: &str) -> Verdict {
    if a == b {
        return Same;
    }
    let events = |s: &str| -> Vec<(String, Value)> {
        s.split("\n\n")
            .filter(|f| !f.is_empty())
            .map(|f| {
                let (name, data) = f.split_once("\ndata: ").unwrap();
                (name.to_string(), serde_json::from_str(data).unwrap())
            })
            .collect()
    };
    let (ea, eb) = (events(a), events(b));
    if ea.len() == eb.len() && ea.iter().zip(&eb).all(|((n1, d1), (n2, d2))| n1 == n2 && d1 == d2) { KeyOrder } else { Differs }
}

/// Byte splits to try: every one for a short body, a spread for a long one, plus fixed chunk sizes.
fn splits(body: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut out: Vec<Vec<&[u8]>> = vec![vec![body]];
    let step = if body.len() <= 2000 { 1 } else { 97 };
    for at in (1..body.len()).step_by(step) {
        out.push(vec![&body[..at], &body[at..]]);
    }
    for n in [1, 2, 3, 7, 64] {
        out.push(body.chunks(n).collect());
    }
    out
}

struct Report {
    verdicts: BTreeMap<(String, Stage), Verdict>,
    notes: Vec<String>,
    runs: usize,
}

impl Report {
    fn record(&mut self, case: &str, stage: Stage, verdict: Verdict, note: impl FnOnce() -> String) {
        let slot = self.verdicts.entry((case.to_string(), stage)).or_insert(Same);
        if verdict as u8 > *slot as u8 {
            *slot = verdict;
            self.notes.push(format!("{case} {stage:?} {verdict:?}: {}", note()));
        }
    }
}

fn check(report: &mut Report, case: &str, body: &[u8]) {
    let (g_decoded, g_outcome) = gateway_side(body);
    for chunks in splits(body) {
        report.runs += 1;
        let (m_decoded, m_outcome) = model_side(&chunks);
        let decode = match (&g_decoded, &m_decoded) {
            (Ok(a), Ok(b)) => list_verdict(a, b),
            (Err(_), Err(_)) => Same,
            _ => Differs,
        };
        report.record(case, Decode, decode, || format!("gateway {g_decoded:?}\n  model {m_decoded:?}"));
        report.record(case, Accumulate, outcome_verdict(&g_outcome, &m_outcome), || format!("gateway {g_outcome:?}\n  model {m_outcome:?}"));
        let (g_tap, m_tap) = (gateway_tap(&chunks), model_tap(&chunks));
        report.record(case, Tap, list_verdict(&g_tap, &m_tap), || format!("gateway {g_tap:?}\n  model {m_tap:?}"));
    }
    // The writer, given the same message: what the gateway rebuilt.
    if let Outcome::Message(m) = &g_outcome {
        render_check(report, case, m);
    }
}

fn render_check(report: &mut Report, case: &str, message: &Value) {
    let gateway = render_sse(message);
    match model_render(message) {
        Ok(model) => report.record(case, Render, sse_verdict(&gateway, &model), || {
            let (g, m) = gateway.lines().zip(model.lines()).find(|(g, m)| g != m).unwrap_or_default();
            format!("first differing line:\n  gateway {g}\n  model   {m}")
        }),
        Err(e) => report.record(case, Render, Differs, || e),
    }
}

/// A turn the gateway served: its tool loop over a fake web, as a streaming client gets it.
async fn served_turn() -> Value {
    struct Web;
    impl WebBackend for Web {
        fn search<'a>(&'a self, query: &'a str, _: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
            Box::pin(async move { json!([{"title": format!("About {query}"), "url": "https://example.com/a", "page_age": "2 days ago", "content": "text"}]) })
        }
        fn fetch<'a>(&'a self, url: &'a str, _: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
            Box::pin(async move { json!({"type": "web_fetch_result", "url": url, "content": {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "page"}}}) })
        }
    }
    let rec = fixture("claude_code_search_call.json");
    let first = recorded_stream(
        &rec["response"]["message_start"],
        &[json!({"type": "text", "text": "Searching."}), json!({"type": "tool_use", "id": "toolu_9", "name": "web_search", "input": {"query": "q"}})],
        &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 30}}),
    );
    let second = recorded_stream(&rec["response"]["message_start"], rec["response"]["content"].as_array().unwrap()[2..].as_ref(), &rec["response"]["message_delta"]);
    let replies = std::sync::Mutex::new(vec![second, first]);
    let upstream = move |_req: Value| -> BoxFuture<'static, Result<Value, UpstreamError>> {
        let body = replies.lock().unwrap().pop().unwrap();
        Box::pin(async move { accumulate(sse_events(&String::from_utf8_lossy(&body)).unwrap()) })
    };
    webtools::serve(&rec["request"], &Web, &upstream).await.unwrap()
}

#[tokio::test]
async fn the_gateways_stream_code_and_mirage_models_agree_except_where_listed() {
    let mut report = Report { verdicts: BTreeMap::new(), notes: Vec::new(), runs: 0 };
    let cases: Vec<(String, Vec<u8>)> = recorded_cases().into_iter().chain(crafted_cases()).collect();
    for (name, body) in &cases {
        check(&mut report, name, body);
        let crlf = String::from_utf8_lossy(body).replace('\n', "\r\n").into_bytes();
        if !body.contains(&b'\r') && crlf != *body && name != "invalid-utf8" {
            check(&mut report, name, &crlf);
        }
    }
    render_check(&mut report, "served-turn", &served_turn().await);

    for (stage, verdicts) in [Decode, Accumulate, Render, Tap].map(|s| (s, report.verdicts.iter().filter(|((_, st), _)| *st == s).collect::<Vec<_>>())) {
        let count = |v: Verdict| verdicts.iter().filter(|(_, x)| **x == v).count();
        println!("{stage:?}: {} cases, {} same, {} key order, {} error text, {} differ", verdicts.len(), count(Same), count(KeyOrder), count(ErrorText), count(Differs));
    }
    println!("{} cases ({} recorded), {} decoder runs", cases.len() + 1, recorded_cases().len(), report.runs);
    for n in &report.notes {
        println!("{n}\n");
    }

    // Key order: every message the two rebuild or write differs in it (see KEY_ORDER), so it isn't
    // listed case by case; anything more than key order is.
    let found: Vec<(String, Stage, Verdict)> =
        report.verdicts.iter().filter(|((_, s), v)| !matches!((s, v), (_, Same) | (Accumulate | Render, KeyOrder))).map(|((c, s), v)| (c.clone(), *s, *v)).collect();
    let expected: Vec<(String, Stage, Verdict)> = EXPECTED.iter().map(|(c, s, v)| (c.to_string(), *s, *v)).collect();
    let listed = |rows: &[(String, Stage, Verdict)]| rows.iter().map(|(c, s, v)| format!("    (\"{c}\", {s:?}, {v:?}),")).collect::<Vec<_>>().join("\n");
    assert_eq!(found, expected, "verdicts changed; found:\n{}", listed(&found));
    let same: Vec<&String> = report.verdicts.iter().filter(|((_, s), v)| matches!(s, Accumulate | Render) && **v == Same).map(|((c, _), _)| c).collect();
    assert_eq!(same, KEY_ORDER_SAME, "cases whose message comes out byte for byte the same");
}

#[test]
fn both_sides_give_an_error_type_the_same_status() {
    let kinds = [
        "invalid_request_error",
        "authentication_error",
        "billing_error",
        "permission_error",
        "not_found_error",
        "request_too_large",
        "rate_limit_error",
        "api_error",
        "timeout_error",
        "overloaded_error",
        "",
        "brand_new_error",
    ];
    for kind in kinds {
        let model = match Error::from_stream_error(&ApiErrorBody { kind: kind.into(), message: "m".into(), extra: Map::new() }) {
            Error::Api { status, .. } => status,
            other => panic!("{other:?}"),
        };
        assert_eq!(error_status(kind), model, "{kind}");
    }
}
